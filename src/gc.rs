//! Thread-local, non-moving generational mark/sweep.
//!
//! At a mutator boundary all survivors of the last cycle are old and
//! marked. Each subsequent allocation contributes a young bit. A minor
//! collection visits only nursery pages and remembered old sources.
//! See docs/design.md for invariants, including panic and TLS handling.

mod incremental;
mod page;

use crate::trace::Trace;
use page::Block;
pub(crate) use page::{GcBoxHeader, Slot};
use std::alloc::Layout;
use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::mem;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::ptr::{self, NonNull};
use std::thread::LocalKey;
#[cfg(feature = "profile")]
use std::time::Instant;

type Work = RefCell<Vec<Slot>>;

thread_local! {
    static HEAP: RefCell<Heap> = RefCell::new(Heap::default());
    // These keys deliberately have no destructors. Trace, Drop and
    // finalization can run while HEAP itself is being destroyed.
    static WORK: Cell<*const Work> = const { Cell::new(ptr::null()) };
    static OWNER: Cell<Option<Slot>> = const { Cell::new(None) };
    static DIRTY: Cell<Option<Block>> = const { Cell::new(None) };
    static DROPPING: Cell<bool> = const { Cell::new(false) };
    static ROOT_ADDED: Cell<bool> = const { Cell::new(false) };
    static EDITING: Cell<bool> = const { Cell::new(false) };
    static FULL_REQUIRED: Cell<bool> = const { Cell::new(false) };
}

struct Reset<T: Copy + 'static>(&'static LocalKey<Cell<T>>, T);

impl<T: Copy> Reset<T> {
    #[inline]
    fn enter(key: &'static LocalKey<Cell<T>>, value: T) -> Self {
        Self(key, key.replace(value))
    }
}

impl<T: Copy> Drop for Reset<T> {
    #[inline]
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

/// True outside the phase in which the collector runs destructors.
#[must_use]
#[inline]
pub fn finalizer_safe() -> bool {
    !DROPPING.get()
}

#[inline]
pub(crate) fn owner() -> Option<Slot> {
    OWNER.get()
}

#[inline]
pub(crate) fn with_owner<R>(parent: Option<Slot>, f: impl FnOnce() -> R) -> R {
    let _reset = Reset::enter(&OWNER, parent);
    f()
}

// Short internal operations on edge arrays never invoke user callbacks.
// Defend against reentrant collection from allocation and panic hooks.
pub(crate) fn edit_edges<R>(f: impl FnOnce() -> R) -> R {
    let _guard = Reset::enter(&EDITING, true);
    f()
}

// One bit per dirty old object, one linked list entry per dirty page.
// No allocation, page lookup by interior address, or heap borrow.
#[inline]
pub(crate) fn remember(parent: Option<Slot>) {
    ROOT_ADDED.set(true);
    let Some(slot) = parent else {
        // A manual Trace implementation attached an edge outside the
        // usual ownership traversal. Do not rely on a partial barrier.
        FULL_REQUIRED.set(true);
        return;
    };
    let page = slot.block();
    let bit = slot.bit();
    if page.young.get() & bit == 0 {
        let dirty = page.dirty.get();
        if dirty == 0 {
            page.next_dirty.set(DIRTY.replace(Some(page)));
        }
        page.dirty.set(dirty | bit);
    }
}

// Copying an edge from a shared borrow does not create an external
// root. The insertion must therefore do the incremental barrier itself.
// remember also requests a fresh traversal if a finalizer added the edge.
#[inline]
pub(crate) fn insert_edge(parent: Option<Slot>, target: Slot) {
    remember(parent);
    if incremental::active() {
        incremental::shade(target);
    }
}

#[inline]
pub(crate) fn mark(slot: Slot) {
    if incremental::scanning() {
        return incremental::shade(slot);
    }
    let page = slot.block();
    let bit = slot.bit();
    let marks = page.marks.get();
    if marks & bit == 0 {
        let work = WORK.get();
        assert!(!work.is_null(), "Gc::trace outside marking");
        page.marks.set(marks | bit);
        // SAFETY: mark_from_roots installs a shared reference until
        // Reset drops, including unwinding. No borrow spans user code.
        unsafe { &*work }.borrow_mut().push(slot);
    }
}

#[repr(C)]
pub(crate) struct GcBox<T: ?Sized + 'static> {
    header: GcBoxHeader,
    data: T,
}

impl<T: ?Sized> GcBox<T> {
    #[inline]
    pub(crate) fn value(&self) -> &T {
        &self.data
    }

    pub(crate) fn value_ptr(this: *const GcBox<T>) -> *const T {
        // SAFETY: all callers supply a live GcBox, with correct metadata.
        unsafe { ptr::addr_of!((*this).data) }
    }
}

impl<T: Trace> GcBox<T> {
    #[inline]
    pub(crate) fn new(value: T) -> NonNull<Self> {
        HEAP.with(|heap| {
            let mut heap = heap.borrow_mut();
            let layout = Layout::new::<Self>();
            // SAFETY: the TypeId identifies the only type stored in the
            // pool. No code can collect between reservation and write.
            unsafe {
                let slot = heap.reserve(
                    Some(TypeId::of::<T>()),
                    layout,
                    mem::needs_drop::<T>(),
                    |p| p.cast::<Self>(),
                );
                let p = slot.ptr().cast::<Self>();
                ptr::addr_of_mut!((*p).data).write(value);
                NonNull::new_unchecked(p)
            }
        })
    }

    #[cfg(not(feature = "nightly"))]
    pub(crate) fn from_box(value: Box<T>) -> NonNull<Self> {
        // Move directly between allocations, avoiding a stack-sized
        // temporary for large boxed arrays.
        HEAP.with(|heap| {
            let mut heap = heap.borrow_mut();
            let layout = Layout::new::<Self>();
            // SAFETY: reserve before consuming the Box. On success the
            // original allocation is freed without dropping the moved T.
            unsafe {
                let slot = heap.reserve(
                    Some(TypeId::of::<T>()),
                    layout,
                    mem::needs_drop::<T>(),
                    |p| p.cast::<Self>(),
                );
                let p = slot.ptr().cast::<Self>();
                let raw = Box::into_raw(value);
                if mem::size_of::<T>() != 0 {
                    ptr::copy_nonoverlapping(raw, ptr::addr_of_mut!((*p).data), 1);
                    std::alloc::dealloc(raw.cast(), Layout::new::<T>());
                }
                NonNull::new_unchecked(p)
            }
        })
    }
}

#[cfg(feature = "nightly")]
impl<T: Trace + std::marker::Unsize<dyn Trace> + ?Sized> GcBox<T> {
    pub(crate) fn from_box(value: Box<T>) -> NonNull<Self> {
        let data_layout = Layout::for_value(&*value);
        let (layout, offset) = Layout::new::<GcBoxHeader>().extend(data_layout).unwrap();
        let metadata = ptr::metadata(&*value);
        let make_ptr = |addr: *mut u8| ptr::from_raw_parts_mut::<Self>(addr.cast::<()>(), metadata);
        HEAP.with(|heap| {
            let mut heap = heap.borrow_mut();
            // SAFETY: use a dedicated page since two values of one DST
            // may have different sizes, alignments or vtables.
            unsafe {
                let slot = heap.reserve(None, layout.pad_to_align(), true, |p| make_ptr(p));
                let raw = Box::into_raw(value).cast::<u8>();
                if data_layout.size() != 0 {
                    ptr::copy_nonoverlapping(raw, slot.ptr().add(offset), data_layout.size());
                    std::alloc::dealloc(raw, data_layout);
                }
                NonNull::new_unchecked(make_ptr(slot.ptr()))
            }
        })
    }
}

const DEDICATED: usize = usize::MAX;

struct Pool {
    ty: TypeId,
    available: Vec<Block>,
}

#[derive(Default)]
struct Heap {
    pools: Vec<Pool>,
    by_type: std::collections::BTreeMap<TypeId, usize>,
    recent: usize,
    pages: Vec<Block>,
    nursery: Vec<Block>,
    work: Work,
    nursery_bytes: usize,
    since_full: usize,
    next_slice: usize,
    synchronous: bool,
    last_live: usize,
    stats: GcStats,
    metrics: GcMetrics,
    config: GcConfig,
}

impl Drop for Heap {
    fn drop(&mut self) {
        if !self.config.leak_on_drop && !std::thread::panicking() {
            // TLS destructors must not unwind. A finalizer might itself
            // touch an already destroyed TLS key. Leave the affected
            // allocations intact on failure, including any panic payload.
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| self.collect(true))) {
                mem::forget(payload);
            }
        }
        // Other TLS destructors may hold roots. Leave their pages valid
        // until thread exit. Block is a non-owning pointer.
    }
}

impl Heap {
    #[inline]
    fn pool(&mut self, ty: TypeId) -> usize {
        if self.pools.get(self.recent).is_some_and(|p| p.ty == ty) {
            return self.recent;
        }
        self.recent = *self.by_type.entry(ty).or_insert_with(|| {
            self.pools.push(Pool {
                ty,
                available: Vec::new(),
            });
            self.pools.len() - 1
        });
        self.recent
    }

    #[inline]
    unsafe fn reserve(
        &mut self,
        ty: Option<TypeId>,
        layout: Layout,
        needs_drop: bool,
        erase: impl FnOnce(*mut u8) -> *mut GcBox<dyn Trace>,
    ) -> Slot {
        if self.nursery_bytes >= self.config.threshold
            || (incremental::active() && self.nursery_bytes >= self.next_slice)
        {
            self.auto_collect();
        }
        let pool = if layout.size() > page::MAX_PAYLOAD / 2 {
            DEDICATED
        } else {
            ty.map_or(DEDICATED, |id| self.pool(id))
        };
        let page = match self.pools.get(pool).and_then(|p| p.available.last()) {
            Some(&p) => p,
            None => {
                // SAFETY: the caller supplies the layout and matching
                // vtable, and all members of this pool have the same type.
                let p = unsafe { Block::new(pool, self.pages.len(), layout, needs_drop, erase) };
                self.pages.push(p);
                self.metrics.reserved_bytes += p.reserved();
                self.metrics.page_allocations = self.metrics.page_allocations.saturating_add(1);
                if pool != DEDICATED {
                    self.pools[pool].available.push(p);
                }
                p
            }
        };
        if page.young.get() == 0 {
            self.nursery.push(page);
        }
        // SAFETY: available pages have a vacant slot, and the caller
        // initializes it immediately with no intervening callback.
        let slot = unsafe { page.reserve() };
        if page.is_full() && pool != DEDICATED {
            self.pools[pool].available.pop();
        }
        self.stats.bytes_allocated += layout.size();
        self.nursery_bytes += layout.size();
        self.since_full = self.since_full.saturating_add(layout.size());
        self.metrics.live_objects += 1;
        slot
    }

    #[cold]
    fn auto_collect(&mut self) {
        #[cfg(feature = "profile")]
        let started = Instant::now();
        let budget = self.config.threshold.max(1);
        let old = self.stats.bytes_allocated - self.nursery_bytes;
        let growth_limit = (self.last_live as f64 / self.config.used_space_ratio) as usize;
        let full = old >= growth_limit.max(self.last_live.saturating_add(budget.saturating_mul(2)))
            || self.since_full
                >= budget
                    .saturating_mul(16)
                    .max(self.last_live.saturating_mul(2));
        // On small heaps the extra nursery scan and incremental barriers
        // cost more than a single pass. Larger heaps get scheduled slices.
        if incremental::active()
            || (full && !self.synchronous && old >= 128 * 1024 && self.metrics.live_objects >= 8192)
        {
            self.step(1024);
        } else {
            self.collect(full);
        }
        #[cfg(feature = "profile")]
        self.record_pause(started.elapsed());
    }

    #[cfg(feature = "profile")]
    fn record_pause(&mut self, elapsed: std::time::Duration) {
        self.metrics.last_pause = elapsed;
        self.metrics.max_pause = self.metrics.max_pause.max(elapsed);
    }

    fn mark_from_roots(&self, full: bool, remark: bool) -> (usize, usize) {
        let _reset = Reset::enter(&WORK, &self.work);
        self.work.borrow_mut().clear();
        let pages = if full { &self.pages } else { &self.nursery };
        // During a remark retain *all* original survivors. A previously
        // live object could lose its last root and gain an edge to a
        // candidate in the same finalizer. Both must survive this cycle.
        for &p in pages {
            let old = if full {
                0
            } else {
                p.occupied.get() & !p.young.get()
            };
            p.prune_roots(!old);
            let kept = if remark { p.marks.get() } else { old };
            p.marks.set(kept | p.roots.get());
        }
        let mut traced = 0;
        let mut remembered = 0;
        let mut visit = |slot: Slot| {
            traced += 1;
            slot.trace();
            loop {
                let next = self.work.borrow_mut().pop();
                let Some(child) = next else { break };
                traced += 1;
                child.trace();
            }
        };
        for &p in pages {
            let scope = if full {
                p.occupied.get()
            } else {
                p.young.get()
            };
            let seeds = if remark { p.marks.get() } else { p.roots.get() };
            p.visit(scope & seeds, &mut visit);
        }
        if !full {
            let mut source = DIRTY.get();
            while let Some(p) = source {
                let dirty = p.dirty.get();
                remembered += dirty.count_ones() as usize;
                p.visit(dirty, &mut visit);
                source = p.next_dirty.get();
            }
        }
        (traced, remembered)
    }

    fn forget_dirty() {
        let mut source = DIRTY.take();
        while let Some(p) = source {
            p.dirty.set(0);
            source = p.next_dirty.take();
        }
    }

    fn collect(&mut self, requested_full: bool) {
        assert!(!EDITING.get(), "collection during an edge edit");
        let full = requested_full || FULL_REQUIRED.get();
        if full {
            incremental::cancel();
        }
        self.collect_inner(full, false);
    }

    fn finish_major(&mut self) {
        self.metrics.incremental_collections =
            self.metrics.incremental_collections.saturating_add(1);
        self.collect_inner(true, true);
    }

    fn collect_inner(&mut self, full: bool, finishing: bool) {
        // An unwind from tracing/finalization cannot leave a partial
        // mark in use by a later minor collection.
        FULL_REQUIRED.set(true);
        #[cfg(feature = "profile")]
        let start = Instant::now();
        let (traced, remembered) = self.mark_from_roots(full && !finishing, false);
        if finishing {
            for &p in &self.pages {
                p.marks.set(p.marks.get() & !p.white.get());
            }
        }
        self.metrics.traced_objects = self.metrics.traced_objects.saturating_add(traced);
        self.metrics.remembered_objects =
            self.metrics.remembered_objects.saturating_add(remembered);
        #[cfg(feature = "profile")]
        let marked = Instant::now();
        ROOT_ADDED.set(false);
        let pages = if full { &self.pages } else { &self.nursery };
        for &page in pages {
            let dead = page.occupied.get() & !page.marks.get();
            page.visit(dead, Slot::finalize);
        }

        // All finalization glue ran. If no root was added and no heap
        // edge changed, reachability can only have decreased.
        if ROOT_ADDED.get() {
            self.metrics.remarks = self.metrics.remarks.saturating_add(1);
            let (traced, remembered) = self.mark_from_roots(full, true);
            self.metrics.traced_objects = self.metrics.traced_objects.saturating_add(traced);
            self.metrics.remembered_objects =
                self.metrics.remembered_objects.saturating_add(remembered);
        }
        #[cfg(feature = "profile")]
        let finalized = Instant::now();
        Self::forget_dirty();
        let panic = self.sweep(full);
        self.stats.collections_performed = self.stats.collections_performed.saturating_add(1);
        self.nursery_bytes = 0;
        if full {
            self.since_full = 0;
            self.last_live = self.stats.bytes_allocated;
            self.metrics.major_collections = self.metrics.major_collections.saturating_add(1);
        } else {
            self.metrics.minor_collections = self.metrics.minor_collections.saturating_add(1);
        }
        FULL_REQUIRED.set(false);
        #[cfg(feature = "profile")]
        {
            let end = Instant::now();
            let elapsed = end - start;
            self.metrics.mark_time += marked - start;
            self.metrics.finalize_time += finalized - marked;
            self.metrics.sweep_time += end - finalized;
            self.record_pause(elapsed);
        }
        if let Some(payload) = panic {
            resume_unwind(payload);
        }
    }

    fn sweep(&mut self, full: bool) -> Option<Box<dyn std::any::Any + Send>> {
        let _guard = Reset::enter(&DROPPING, true);
        let mut panic = None;
        let mut large_garbage = false;
        let pages = if full { &self.pages } else { &self.nursery };
        for &p in pages {
            let occupied = p.occupied.get();
            let live = p.marks.get();
            let mut dead = occupied & !live;
            p.young.set(0);
            if dead == 0 {
                continue;
            }
            let count = dead.count_ones() as usize;
            self.stats.bytes_allocated -= count * p.stride;
            self.metrics.live_objects -= count;
            self.metrics.reclaimed_objects = self.metrics.reclaimed_objects.saturating_add(count);
            // Finish the entire dead set even if an individual destructor
            // panics. No later GC can revisit a partly dropped object.
            if p.needs_drop {
                while dead != 0 {
                    let i = dead.trailing_zeros();
                    dead &= dead - 1;
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: finalization and any remark completed.
                        // No live reference reaches a white slot.
                        unsafe { p.drop_data(i) }
                    }));
                    if let Err(payload) = result {
                        if panic.is_some() {
                            // Dropping a second panic payload can itself panic.
                            mem::forget(payload);
                        } else {
                            panic = Some(payload);
                        }
                    }
                }
            }
            if p.pool == DEDICATED {
                large_garbage = true;
            } else if !full && p.is_full() {
                self.pools[p.pool].available.push(p);
            }
            debug_assert_eq!(p.roots.get() & !live, 0);
            p.occupied.set(live);
        }
        // Drops may mutate other still-live cells. Every survivor is now
        // old, so none of those writes can target a remaining young slot.
        Self::forget_dirty();
        if full {
            self.nursery.clear();
            for pool in &mut self.pools {
                pool.available.clear();
            }
            let mut index = 0;
            self.pages.retain(|&p| {
                if p.occupied.get() == 0 {
                    self.metrics.reserved_bytes -= p.reserved();
                    // SAFETY: empty block with no work-list, pool or dirty links.
                    unsafe { p.free() };
                    false
                } else {
                    p.index.set(index);
                    index += 1;
                    if p.pool != DEDICATED && !p.is_full() {
                        self.pools[p.pool].available.push(p);
                    }
                    true
                }
            });
        } else if large_garbage {
            // Large and dynamically sized objects have dedicated pages.
            // Removing one must not turn a nursery cycle into a heap scan.
            for p in self.nursery.drain(..) {
                if p.pool == DEDICATED && p.occupied.get() == 0 {
                    let index = p.index.get();
                    let removed = self.pages.swap_remove(index);
                    debug_assert_eq!(p, removed);
                    if let Some(moved) = self.pages.get(index) {
                        moved.index.set(index);
                    }
                    self.metrics.reserved_bytes -= p.reserved();
                    // SAFETY: no pools refer to dedicated pages. All work
                    // and dirty queues are empty for this dead young slot.
                    unsafe { p.free() };
                }
            }
        } else {
            self.nursery.clear();
        }
        panic
    }
}

/// Immediately run a full collection on this thread, including old cycles.
///
/// # Panics
/// Panics on reentry from collection or configuration callbacks.
pub fn force_collect() {
    HEAP.with(|heap| heap.borrow_mut().collect(true));
}

/// Collect the nursery, promoting survivors. Garbage in the old generation
/// may remain until the next full collection. Normally automatic.
///
/// # Panics
/// Panics on reentry from collection or configuration callbacks.
pub fn collect_young() {
    HEAP.with(|heap| heap.borrow_mut().collect(false));
}

/// Start or continue incremental old-generation marking. Returns `true`
/// when a major cycle finishes. Automatic collection also makes progress.
///
/// The positive budget counts traced objects (rounded up by at most 63),
/// not time. Root snapshotting, nursery collection, finalization, tracing
/// one large container, and reclamation may all exceed a slice's budget.
/// Use [`force_collect`] for exact, immediate reachability.
///
/// # Panics
/// Panics for zero budget or reentry during collection or configuration.
pub fn collect_step(budget: usize) -> bool {
    assert!(budget != 0, "zero mark budget");
    HEAP.with(|heap| {
        let mut heap = heap.borrow_mut();
        #[cfg(feature = "profile")]
        let started = Instant::now();
        let complete = heap.step(budget);
        #[cfg(feature = "profile")]
        heap.record_pause(started.elapsed());
        complete
    })
}

/// Enable or disable auto-scheduled incremental marking for this thread.
/// An in-flight cycle will still finish. Explicit steps remain available.
#[cfg(feature = "unstable-config")]
pub fn set_incremental(enabled: bool) {
    HEAP.with(|heap| heap.borrow_mut().synchronous = !enabled);
}

/// Per-thread configuration, available with `unstable-config`.
#[derive(Clone)]
pub struct GcConfig {
    /// Allocation budget in GcBox bytes between automatic collections.
    pub threshold: usize,
    /// Target live fraction used to schedule major collections.
    pub used_space_ratio: f64,
    /// Skip the last collection at thread exit.
    pub leak_on_drop: bool,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            threshold: 128 * 1024,
            used_space_ratio: 0.7,
            leak_on_drop: false,
        }
    }
}

/// Update this thread's collection policy. The ratio must be in (0, 1].
#[cfg(feature = "unstable-config")]
pub fn configure(configurer: impl FnOnce(&mut GcConfig)) {
    HEAP.with(|heap| {
        let mut heap = heap.borrow_mut();
        let mut config = heap.config.clone();
        configurer(&mut config);
        assert!(config.used_space_ratio > 0.0 && config.used_space_ratio <= 1.0);
        heap.config = config;
    });
}

/// Current allocation accounting for this thread.
#[derive(Clone, Default, Debug)]
pub struct GcStats {
    /// Bytes in occupied slots, including headers and padding.
    pub bytes_allocated: usize,
    /// Completed nursery and major cycles, excluding individual mark slices.
    pub collections_performed: usize,
}

/// Snapshot of this thread's allocation statistics.
#[cfg(feature = "unstable-stats")]
#[must_use]
pub fn stats() -> GcStats {
    HEAP.with(|heap| heap.borrow().stats.clone())
}

/// Cumulative per-thread counters saturate at `usize::MAX`.
/// Live objects and reserved bytes are
/// current gauges. Bytes do not include external buffers (e.g., Vec data).
#[derive(Default, Clone, Debug)]
pub struct GcMetrics {
    /// Occupied slots, including garbage not yet reclaimed.
    pub live_objects: usize,
    /// Bytes of allocated pages, including vacant slots and page metadata.
    pub reserved_bytes: usize,
    /// Cumulative page allocations, including dedicated large objects.
    pub page_allocations: usize,
    /// Incremental old-generation marking slices executed.
    pub mark_slices: usize,
    /// Major collections completed via incremental marking.
    pub incremental_collections: usize,
    /// Completed young-generation collections.
    pub minor_collections: usize,
    /// Completed major collections, including incremental cycles.
    pub major_collections: usize,
    /// Trace invocations on managed objects, including repeated visits.
    pub traced_objects: usize,
    /// Dirty old sources visited by nursery scans.
    pub remembered_objects: usize,
    /// Slots reclaimed by completed collections.
    pub reclaimed_objects: usize,
    /// Additional traversals because finalizers may have changed reachability.
    pub remarks: usize,
    #[cfg(feature = "profile")]
    /// Cumulative marking time, including incremental work and snapshots.
    pub mark_time: std::time::Duration,
    #[cfg(feature = "profile")]
    /// Cumulative finalizer and resurrection remark time.
    pub finalize_time: std::time::Duration,
    #[cfg(feature = "profile")]
    /// Cumulative reclamation time, including Rust destructors.
    pub sweep_time: std::time::Duration,
    #[cfg(feature = "profile")]
    /// Wall time in the last collection call or automatic trigger.
    pub last_pause: std::time::Duration,
    #[cfg(feature = "profile")]
    /// Longest collection call or automatic trigger, including nested phases.
    pub max_pause: std::time::Duration,
    #[cfg(feature = "profile")]
    /// Longest incremental marking slice, excluding nursery and final cleanup.
    pub max_mark_slice: std::time::Duration,
}

/// Collector work counters, plus phase timing when `profile` is enabled.
#[cfg(feature = "unstable-stats")]
#[must_use]
pub fn metrics() -> GcMetrics {
    HEAP.with(|heap| heap.borrow().metrics.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_statistics_cannot_interrupt_reclamation() {
        // A long-running 32-bit process can reach these counts.
        HEAP.with(|h| {
            let mut h = h.borrow_mut();
            h.stats.collections_performed = usize::MAX;
            h.metrics.page_allocations = usize::MAX;
            h.metrics.major_collections = usize::MAX;
            h.metrics.reclaimed_objects = usize::MAX;
            h.metrics.traced_objects = usize::MAX;
        });
        let live = crate::Gc::new(17u32);
        drop(crate::Gc::new(7u32));
        force_collect();
        assert_eq!(*live, 17);
        drop(live);
        force_collect();
        HEAP.with(|h| {
            let h = h.borrow();
            assert_eq!(h.stats.collections_performed, usize::MAX);
            assert_eq!(h.metrics.reclaimed_objects, usize::MAX);
            assert_eq!(h.metrics.reserved_bytes, 0);
            assert_eq!(h.stats.bytes_allocated, 0);
        });
    }
}
