//! Stable 64-slot pages. A slot belongs to exactly one state:
//!   available in a locked bin -> reserved by one shard -> initialized
//!   -> retired by one collector -> available in the bin.
//! The cache and collector never access one another's slot bytes. Reserved
//! bits prevent freeing the page even when a shard goes idle. Oversized or
//! over-aligned records use their own allocation.
use parking_lot::Mutex;
use std::alloc::{alloc, dealloc, handle_alloc_error, Layout};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

const STEP: usize = 16;
const CLASSES: usize = 16;
// Keep enough complete pages to reuse one ordinary nursery burst.
// A full request explicitly returns the surplus to the allocator.
const IDLE_PAGES: usize = 8;
const BURST_PAGES: usize = 128;
const BURST_BYTES: usize = 512 * 1024;
const SLOTS: usize = 64;

// Align for the strongest pooled type. Requesting over-aligned storage
// here can turn every fresh 64-slot page into an aligned allocator call.
#[repr(C, align(16))]
struct Meta {
    // Private to each collection domain, merged under the bin lock.
    retired: [AtomicU64; 2],
    // Both fields are accessed under BINS[class]. The position is
    // meaningful only when the page is in the partial list.
    available: AtomicU64,
    position: AtomicUsize,
}
const OFFSET: usize = std::mem::size_of::<Meta>();
const _: () = assert!(std::mem::align_of::<Meta>() >= STEP && OFFSET.is_multiple_of(STEP));

#[derive(Clone, Copy)]
struct Page(NonNull<Meta>);
// SAFETY: copyable pointer, no implicit access to any slot. The allocator
// synchronizes ownership transfers via bin, shard and collector locks.
unsafe impl Send for Page {}

impl Page {
    fn layout(class: usize) -> Layout {
        Layout::from_size_align(
            OFFSET + (class + 1) * STEP * SLOTS,
            std::mem::align_of::<Meta>(),
        )
        .unwrap()
    }

    fn create(class: usize) -> Self {
        let layout = Self::layout(class);
        // SAFETY: positive layout size, aligned storage, initialized header.
        let ptr = unsafe { alloc(layout) };
        let Some(ptr) = NonNull::new(ptr.cast::<Meta>()) else {
            handle_alloc_error(layout)
        };
        unsafe {
            ptr.as_ptr().write(Meta {
                retired: [const { AtomicU64::new(0) }; 2],
                available: AtomicU64::new(0),
                position: AtomicUsize::new(0),
            })
        };
        RESERVED.fetch_add(layout.size(), Relaxed);
        CREATED.fetch_add(1, Relaxed);
        Self(ptr)
    }

    /// # Safety
    /// The page must be present in the bin, cached, live or retiring.
    #[inline]
    unsafe fn meta(&self) -> &Meta {
        unsafe { self.0.as_ref() }
    }

    /// # Safety
    /// The entire page must be free and unlinked.
    unsafe fn free(self, class: usize) {
        let layout = Self::layout(class);
        RESERVED.fetch_sub(layout.size(), Relaxed);
        unsafe {
            dealloc(self.0.as_ptr().cast(), layout);
        }
    }
}

// Prioritize partially occupied pages. A bounded cache of *complete*
// pages absorbs a burst without scattering new survivors across them.
struct Bin {
    partial: Vec<Page>,
    empty: Vec<Page>,
}
static BINS: [Mutex<Bin>; CLASSES] = [const {
    Mutex::new(Bin {
        partial: Vec::new(),
        empty: Vec::new(),
    })
}; CLASSES];

/// Called after an explicit full pass. Page reservations still held by
/// writers and partly occupied pages are never eligible for trimming.
pub(crate) fn trim() {
    for (class, lock) in BINS.iter().enumerate() {
        let mut bin = lock.lock();
        if bin.empty.len() > IDLE_PAGES {
            let surplus = bin.empty.split_off(IDLE_PAGES);
            drop(bin);
            for page in surplus {
                // SAFETY: all slots were free when the page was unlinked.
                unsafe { page.free(class) };
            }
        }
    }
}
static RESERVED: AtomicUsize = AtomicUsize::new(0);
static CREATED: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn usage() -> (usize, usize) {
    (RESERVED.load(Relaxed), CREATED.load(Relaxed))
}

struct Reservation {
    page: Page,
    mask: u64,
}

impl Reservation {
    const EMPTY: Self = Self {
        page: Page(NonNull::dangling()),
        mask: 0,
    };

    #[cold]
    fn refill(&mut self, class: usize) {
        let mut bin = BINS[class].lock();
        if let Some(page) = bin.partial.pop().or_else(|| bin.empty.pop()) {
            // SAFETY: under the bin lock the linked page cannot be freed.
            let meta = unsafe { page.meta() };
            self.mask = meta.available.load(Relaxed);
            meta.available.store(0, Relaxed);
            self.page = page;
        } else {
            drop(bin);
            self.page = Page::create(class);
            self.mask = u64::MAX;
        }
        debug_assert_ne!(self.mask, 0);
    }
}

pub(crate) struct Cache([Reservation; CLASSES]);
impl Default for Cache {
    fn default() -> Self {
        Self([const { Reservation::EMPTY }; CLASSES])
    }
}

#[inline]
const fn pooled(layout: Layout) -> bool {
    layout.size() <= STEP * CLASSES && layout.align() <= STEP
}

impl Cache {
    /// # Safety
    /// A caller must fully initialize the record before publication, then
    /// retire this exact pointer and slot index once using its original T.
    #[inline]
    pub(crate) unsafe fn allocate<T>(&mut self) -> (NonNull<T>, u8) {
        let layout = Layout::new::<T>();
        debug_assert_ne!(layout.size(), 0);
        if !pooled(layout) {
            // SAFETY: positive-size record layout; paired with retire.
            let ptr = unsafe { alloc(layout) };
            return (
                NonNull::new(ptr.cast()).unwrap_or_else(|| handle_alloc_error(layout)),
                0,
            );
        }
        let class = (layout.size() - 1) / STEP;
        let cache = &mut self.0[class];
        if cache.mask == 0 {
            cache.refill(class);
        }
        let slot = cache.mask.trailing_zeros() as usize;
        cache.mask &= cache.mask - 1;
        let offset = OFFSET + slot * (class + 1) * STEP;
        // SAFETY: the previous mask owned the selected slot exclusively.
        // All strides and the first slot are aligned to at least STEP.
        let record = unsafe { cache.page.0.byte_add(offset).cast() };
        (record, slot as u8)
    }
}

#[derive(Default)]
pub(crate) struct Recycle {
    pub(crate) domain: usize,
    pages: [Vec<Page>; CLASSES],
}

impl Recycle {
    /// # Safety
    /// Only on the collector thread. Every pointer must come from a matching
    /// allocation, all payloads must be destroyed or forgotten as a closed set.
    #[inline]
    pub(crate) unsafe fn retire<T>(&mut self, ptr: NonNull<T>, slot: u8) {
        let layout = Layout::new::<T>();
        if !pooled(layout) {
            unsafe { dealloc(ptr.as_ptr().cast(), layout) };
            return;
        }
        let class = (layout.size() - 1) / STEP;
        let offset = OFFSET + (slot as usize) * (class + 1) * STEP;
        // SAFETY: the allocation retains full page provenance. No page
        // with even one initialized or retiring slot can have been freed.
        let page = Page(unsafe { ptr.byte_sub(offset).cast() });
        let meta = unsafe { page.meta() };
        let mask = meta.retired[self.domain].load(Relaxed);
        debug_assert_eq!(mask & (1u64 << slot), 0);
        if mask == 0 {
            self.pages[class].push(page);
        }
        meta.retired[self.domain].store(mask | (1u64 << slot), Relaxed);
    }

    pub(crate) fn flush(&mut self) {
        for (class, pages) in self.pages.iter_mut().enumerate() {
            // Bound contention on cache refill. One lock per page group,
            // never one per returned slot.
            if pages.is_empty() {
                continue;
            }
            let limit = (BURST_BYTES / Page::layout(class).size()).clamp(IDLE_PAGES, BURST_PAGES);
            for group in pages.chunks_mut(16) {
                let mut free = 0;
                let mut bin = BINS[class].lock();
                for i in 0..group.len() {
                    let page = group[i];
                    // SAFETY: a bit in retired keeps the page allocated.
                    let meta = unsafe { page.meta() };
                    let old = meta.available.load(Relaxed);
                    let returned = meta.retired[self.domain].load(Relaxed);
                    debug_assert_ne!(returned, 0);
                    debug_assert_eq!(old & returned, 0);
                    meta.retired[self.domain].store(0, Relaxed);
                    let combined = old | returned;
                    if combined == u64::MAX {
                        if old != 0 {
                            let pos = meta.position.load(Relaxed);
                            let removed = bin.partial.swap_remove(pos);
                            debug_assert_eq!(page.0, removed.0);
                            if let Some(moved) = bin.partial.get(pos) {
                                // SAFETY: still linked under the same lock.
                                unsafe { moved.meta() }.position.store(pos, Relaxed);
                            }
                        }
                        if bin.empty.len() < limit {
                            meta.available.store(combined, Relaxed);
                            bin.empty.push(page);
                        } else {
                            // Reuse the already-visited prefix for deferred frees.
                            group[free] = page;
                            free += 1;
                        }
                    } else {
                        if old == 0 {
                            meta.position.store(bin.partial.len(), Relaxed);
                            bin.partial.push(page);
                        }
                        meta.available.store(combined, Relaxed);
                    }
                }
                drop(bin);
                for &page in &group[..free] {
                    // SAFETY: all 64 slots are available and the page is
                    // no longer in either free list. Deallocate after
                    // releasing the lock shared with the allocating threads.
                    unsafe { page.free(class) };
                }
            }
            pages.clear();
        }
    }
}
