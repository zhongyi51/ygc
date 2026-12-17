//! The raw storage boundary. A page is a single allocation containing a
//! descriptor followed by up to 64 identical, non-moving GcBox slots.
//!
//! Block and Slot are private capabilities, not owning smart pointers.
//! Heap owns every block. No block is freed until its bitmaps are empty
//! and all work queues and pool indices have been cleared. Detached
//! payloads are accessible only to the sweeper holding their dead mask.
//! Erased pointers retain the provenance of the whole allocation.

use super::{GcBox, Trace};
use std::alloc::{alloc, dealloc, handle_alloc_error, Layout};
use std::cell::Cell;
use std::ops::Deref;
use std::ptr::{self, NonNull};

pub(super) const MAX_PAYLOAD: usize = 32 * 1024;
const INDEX_BITS: u32 = 6;
// Set only for a newly rooted heap edge (Trace::root). Its root index
// entry can stay present through repeated detach/reattach pairs.
const TRANSIENT: u32 = 1 << 31;

#[repr(C, align(8))]
pub(crate) struct GcBoxHeader {
    // High bit = transient root index entry, low bits = exact root count.
    roots: Cell<u32>,
    // (distance to the page, in 8-byte units, minus one) and slot index.
    // The maximum supported repr(align) is 2^29. Over-aligned objects
    // occupy a page alone. Subtracting one makes that offset fit too.
    location: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot(NonNull<GcBoxHeader>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Block(NonNull<Page>);

pub(super) struct Page {
    layout: Layout,
    // All slots have the same vtable, acquired by an ordinary coercion.
    // Only the address changes when visiting a different slot.
    first: *mut GcBox<dyn Trace>,
    pub index: Cell<usize>,
    pub stride: usize,
    pub pool: usize,
    pub capacity: u64,
    pub occupied: Cell<u64>,
    pub roots: Cell<u64>,
    transient: Cell<u64>,
    pub young: Cell<u64>,
    pub marks: Cell<u64>,
    pub white: Cell<u64>,
    pub gray: Cell<u64>,
    pub next_gray: Cell<Option<Block>>,
    pub dirty: Cell<u64>,
    pub next_dirty: Cell<Option<Block>>,
    pub next_free: Cell<Option<Block>>,
    pub needs_drop: bool,
    #[cfg(ygc_legacy)]
    pub needs_finalize: bool,
    #[cfg(feature = "local-mark")]
    pub cache: super::concurrent::PageCache,
}

impl Deref for Block {
    type Target = Page;

    #[inline]
    fn deref(&self) -> &Page {
        // SAFETY: Heap owns this block and has not retired it. Only the
        // descriptor, never the trailing slots, is covered by this borrow.
        unsafe { self.0.as_ref() }
    }
}

impl Block {
    /// SAFETY: erase must supply the exact metadata for each slot's type.
    /// Every slot will be initialized with that type and padded layout.
    pub unsafe fn new(
        pool: usize,
        index: usize,
        slot: Layout,
        needs_drop: bool,
        #[cfg(ygc_legacy)] needs_finalize: bool,
        erase: impl FnOnce(*mut u8) -> *mut GcBox<dyn Trace>,
    ) -> Self {
        let stride = slot.size();
        let count = if pool == super::DEDICATED {
            1
        } else {
            (MAX_PAYLOAD / stride).clamp(1, 64)
        };
        let slots = Layout::from_size_align(count * stride, slot.align()).unwrap();
        let (layout, start) = Layout::new::<Page>().extend(slots).unwrap();
        let layout = layout.pad_to_align();
        let capacity = u64::MAX >> (64 - count);
        let last = start + (count - 1) * stride;
        assert!(last <= 1 << 29 && start % 8 == 0 && stride % 8 == 0);
        // SAFETY: the layout includes a non-empty prefix and aligned slots.
        let base = unsafe { alloc(layout) };
        let Some(raw) = NonNull::new(base.cast::<Page>()) else {
            handle_alloc_error(layout);
        };
        // SAFETY: no reference to the uninitialized slot is formed.
        let first = erase(unsafe { base.add(start) });
        let page = Page {
            layout,
            first,
            index: Cell::new(index),
            stride,
            pool,
            capacity,
            occupied: Cell::new(0),
            roots: Cell::new(0),
            transient: Cell::new(0),
            young: Cell::new(0),
            marks: Cell::new(0),
            white: Cell::new(0),
            gray: Cell::new(0),
            next_gray: Cell::new(None),
            dirty: Cell::new(0),
            next_dirty: Cell::new(None),
            next_free: Cell::new(None),
            needs_drop,
            #[cfg(ygc_legacy)]
            needs_finalize,
            #[cfg(feature = "local-mark")]
            cache: super::concurrent::PageCache::default(),
        };
        // SAFETY: the prefix is aligned and exclusively owned.
        unsafe { raw.as_ptr().write(page) };
        Self(raw)
    }

    pub fn reserved(self) -> usize {
        self.layout.size()
    }

    /// SAFETY: all slots are vacant, and no block or slot pointer will
    /// be used again. Page itself has no destructors.
    pub unsafe fn free(self) {
        debug_assert_eq!(self.occupied.get(), 0);
        debug_assert_eq!(self.dirty.get(), 0);
        debug_assert_eq!(self.gray.get(), 0);
        debug_assert_eq!(self.roots.get(), 0);
        debug_assert_eq!(self.transient.get(), 0);
        debug_assert!(self.next_free.get().is_none());
        let layout = self.layout;
        unsafe { dealloc(self.0.as_ptr().cast(), layout) };
    }

    #[inline]
    pub fn is_full(self) -> bool {
        self.occupied.get() == self.capacity
    }

    /// SAFETY: the caller must initialize the payload before allowing
    /// callbacks or running the collector. At least one slot is vacant.
    #[inline]
    pub unsafe fn reserve(self) -> Slot {
        let occupied = self.occupied.get();
        let index = (self.capacity & !occupied).trailing_zeros();
        debug_assert!(index < 64);
        let mask = 1u64 << index;
        let slot = unsafe { self.at(index) };
        let offset = slot.0.addr().get() - self.0.addr().get();
        let location = ((offset as u32 / 8 - 1) << INDEX_BITS) | index;
        // SAFETY: the free slot is disjoint from all occupied slots.
        unsafe {
            slot.0.as_ptr().write(GcBoxHeader {
                roots: Cell::new(1),
                location,
            });
        }
        #[cfg(feature = "local-mark")]
        self.cache.invalidate();
        self.occupied.set(occupied | mask);
        self.roots.set(self.roots.get() | mask);
        self.young.set(self.young.get() | mask);
        slot
    }

    /// SAFETY: index must belong to this page's capacity.
    #[inline]
    unsafe fn at(self, index: u32) -> Slot {
        let base = self.first.cast::<GcBoxHeader>();
        unsafe {
            Slot(NonNull::new_unchecked(
                base.byte_add(index as usize * self.stride),
            ))
        }
    }

    #[inline]
    #[cfg(ygc_legacy)]
    pub fn visit(self, mut bits: u64, mut f: impl FnMut(Slot)) {
        debug_assert_eq!(bits & !self.occupied.get(), 0);
        while bits != 0 {
            // SAFETY: each bit originally denoted an occupied slot.
            let slot = unsafe { self.at(bits.trailing_zeros()) };
            bits &= bits - 1;
            f(slot);
        }
    }

    // The caller already has the page. Keep its erased vtable and
    // stride available across the whole run of bits, avoiding a dependent
    // load of the page address through every slot header.
    #[inline]
    pub fn trace_bits(self, mut bits: u64) {
        debug_assert_eq!(bits & !self.occupied.get(), 0);
        let first = self.first;
        let stride = self.stride;
        while bits != 0 {
            let index = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            // SAFETY: these are initialized slots sharing this exact vtable.
            // The collector prohibits reclamation during the traversal.
            unsafe { (*first.byte_add(index * stride)).data.trace() };
        }
    }

    // Entries in the root bitmap can outlive the last external root.
    // This avoids two random page writes per edge on every write borrow.
    // A minor only needs exact root information for young slots.
    #[inline]
    pub fn prune_roots(self, scope: u64) {
        let mut pending = self.transient.get() & scope;
        if pending == 0 {
            return;
        }
        self.transient.set(self.transient.get() & !pending);
        let mut roots = self.roots.get();
        while pending != 0 {
            let index = pending.trailing_zeros();
            // SAFETY: transient slots are occupied until after pruning.
            let slot = unsafe { self.at(index) };
            let count = &slot.header().roots;
            debug_assert_ne!(count.get() & TRANSIENT, 0);
            let actual = count.get() & !TRANSIENT;
            count.set(actual);
            if actual == 0 {
                roots &= !(1 << index);
            }
            pending &= pending - 1;
        }
        self.roots.set(roots);
    }

    /// SAFETY: index still holds an initialized payload owned by the sweep.
    /// No live reference reaches its value.
    /// The owner keeps the underlying block until every drop has completed.
    #[inline]
    pub unsafe fn drop_data(self, index: u32) {
        let p = unsafe { self.first.byte_add(index as usize * self.stride) };
        unsafe { ptr::drop_in_place(ptr::addr_of_mut!((*p).data)) }
    }
}

impl Slot {
    /// SAFETY: p has allocation-wide provenance and points to an occupied,
    /// untagged slot. Its lifetime is protected by the collector.
    #[inline]
    pub(crate) unsafe fn of<T: ?Sized>(p: *mut GcBox<T>) -> Self {
        unsafe { Self(NonNull::new_unchecked(p.cast())) }
    }

    #[inline]
    pub fn ptr(self) -> *mut u8 {
        self.0.as_ptr().cast()
    }

    #[inline]
    fn header(&self) -> &GcBoxHeader {
        // SAFETY: only the initialized header of an occupied slot is read.
        unsafe { self.0.as_ref() }
    }

    #[inline]
    pub(super) fn block(self) -> Block {
        let offset = ((self.header().location >> INDEX_BITS) as usize + 1) * 8;
        // SAFETY: reserve encoded the offset from this allocation's prefix.
        // Start with the original raw pointer, not a reborrow of the header.
        unsafe { Block(self.0.byte_sub(offset).cast()) }
    }

    #[inline]
    pub(super) fn bit(self) -> u64 {
        1u64 << (self.header().location & 63)
    }

    #[inline]
    pub(super) fn young(self) -> bool {
        self.block().young.get() & self.bit() != 0
    }

    // Keep the page update and incremental barrier out of the inner
    // loop that temporarily roots a whole container. Each target pays
    // this cost only once until its cached entry is pruned.
    #[inline(never)]
    fn first_root(self, temporary: bool) {
        let page = self.block();
        let bit = self.bit();
        page.roots.set(page.roots.get() | bit);
        if temporary {
            page.transient.set(page.transient.get() | bit);
        }
        #[cfg(ygc_legacy)]
        super::ROOT_ADDED.set(true);
        if super::incremental::active() {
            super::incremental::shade(self);
        }
    }

    #[inline]
    pub(crate) fn add_root(self, temporary: bool) {
        let count = &self.header().roots;
        let old = count.get();
        // A cached entry already ran the barrier this epoch. A nursery
        // scan prunes every young entry and a full snapshot prunes all.
        if old == 0 {
            self.first_root(temporary);
            count.set(if temporary { TRANSIENT | 1 } else { 1 });
            return;
        }
        // A panic midway through rooting a container could leave a
        // mixture of external and internal edges. Fail closed, like Rc.
        let next = old.wrapping_add(1);
        if next & !TRANSIENT == 0 {
            std::process::abort();
        }
        count.set(next);
    }

    #[inline]
    pub(crate) fn remove_root(self) {
        let count = &self.header().roots;
        let old = count.get();
        debug_assert_ne!(old & !TRANSIENT, 0);
        count.set(old - 1);
        if old == 1 {
            let page = self.block();
            page.roots.set(page.roots.get() & !self.bit());
        }
    }

    #[inline]
    pub(super) fn trace(self) {
        let page = self.block();
        // SAFETY: the vtable describes this occupied payload. with_addr
        // keeps the provenance of the original page allocation.
        let p = page.first.with_addr(self.0.addr().get());
        unsafe { (*p).data.trace() }
    }

    #[inline]
    #[cfg(ygc_legacy)]
    pub(super) fn finalize(self) {
        let page = self.block();
        let p = page.first.with_addr(self.0.addr().get());
        // SAFETY: finalizers precede all drops, so the entire graph is valid.
        unsafe { (*p).data.finalize_glue() }
    }
}
