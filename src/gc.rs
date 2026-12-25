//! Thread-local, non-moving generational mark/sweep.
//!
//! At a mutator boundary every old slot is marked. The nursery contains
//! new allocations and at most one retained cohort. A minor collection
//! visits only nursery pages and remembered old sources.
//! See docs/design.md for invariants, including panic and TLS handling.

mod budget;
mod incremental;
mod nursery;
mod page;
mod sweep;

use crate::trace::Trace;
use budget::{Budget, AUTO_OBJECTS};
pub(crate) use page::Slot;
use page::{Block, GcBoxHeader};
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
    // These keys deliberately have no destructors. Tracing and
    // Rust destructors can run while HEAP itself is being destroyed.
    static WORK: Cell<*const Work> = const { Cell::new(ptr::null()) };
    static OWNER: Cell<Option<Slot>> = const { Cell::new(None) };
    static DIRTY: Cell<Option<Block>> = const { Cell::new(None) };
    static DROPPING: Cell<bool> = const { Cell::new(false) };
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

#[inline]
pub(crate) fn dropping() -> bool {
    DROPPING.get()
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
    let Some(slot) = parent else {
        // Defensive fallback for an untracked owner in an unsafe layout.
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

// An old-to-old write needs no generational rescan. Bulk edits must
// conservatively remember the whole source.
#[inline]
pub(crate) fn remember_edge(parent: Option<Slot>, target: Slot) {
    if target.young() {
        remember(parent);
    }
}

// Copying an edge from a shared borrow does not create an external
// root. The insertion must therefore do the incremental barrier itself.
#[inline]
pub(crate) fn insert_edge(parent: Option<Slot>, target: Slot) {
    remember_edge(parent, target);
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

impl<T> GcBox<T> {
    pub(crate) fn value(&self) -> &T {
        &self.data
    }

    pub(crate) fn value_ptr(this: *const Self) -> *const T {
        // SAFETY: the caller supplies a live GcBox.
        unsafe { ptr::addr_of!((*this).data) }
    }

    /// # Safety
    /// `ptr` must be an outstanding `Gc::into_raw` pointer for this T.
    pub(crate) unsafe fn from_value_ptr(ptr: *const T) -> NonNull<Self> {
        // SAFETY: reverse value_ptr within the same allocation. Avoid
        // creating a temporary reference just to compute the data offset.
        unsafe {
            let base = ptr.byte_sub(mem::offset_of!(Self, data)).cast_mut();
            NonNull::new_unchecked(base.cast())
        }
    }
}

impl<T: Trace> GcBox<T> {
    /// # Safety
    /// `write` must initialize the reserved slot without calling user
    /// code, unwinding or reentering the heap.
    #[inline]
    unsafe fn allocate(write: impl FnOnce(*mut T)) -> NonNull<Self> {
        HEAP.with_borrow_mut(|heap| {
            // SAFETY: the pool, slot layout and trace vtable all come from T.
            unsafe {
                let p = heap.reserve::<T>().ptr().cast::<Self>();
                write(ptr::addr_of_mut!((*p).data));
                NonNull::new_unchecked(p)
            }
        })
    }

    #[inline]
    pub(crate) fn new(value: T) -> NonNull<Self> {
        // SAFETY: write initializes the fresh slot exactly once.
        unsafe { Self::allocate(|dst| dst.write(value)) }
    }

    pub(crate) fn from_box(value: Box<T>) -> NonNull<Self> {
        // SAFETY: consume the Box only after reservation. Move the value
        // without a stack-sized temporary, then free its original storage.
        unsafe {
            Self::allocate(|dst| {
                let raw = Box::into_raw(value);
                if mem::size_of::<T>() != 0 {
                    ptr::copy_nonoverlapping(raw, dst, 1);
                    std::alloc::dealloc(raw.cast(), Layout::new::<T>());
                }
            })
        }
    }
}

const DEDICATED: usize = usize::MAX;

struct Pool {
    ty: TypeId,
    // LIFO list of non-full pages. Its link lives in Page, so returning
    // a page during a short destructor slice never grows a Vec.
    available: Option<Block>,
}

impl Pool {
    // Only newly allocated, newly non-full or detached pages may enter
    // the list. The heap owns all pages and clears these links before
    // freeing or quarantining any ordinary page.
    #[inline]
    fn push(&mut self, p: Block) {
        debug_assert!(p.next_free.get().is_none());
        debug_assert!(!p.is_full());
        debug_assert_ne!(self.available, Some(p));
        p.next_free.set(self.available.replace(p));
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Collection {
    AutoMinor,
    Minor,
    Full,
    FinishMark,
}

#[derive(Default)]
struct Heap {
    pools: Vec<Pool>,
    by_type: std::collections::BTreeMap<TypeId, usize>,
    recent: usize,
    pages: Vec<Block>,
    nursery: Vec<Block>,
    pending: std::collections::VecDeque<(Block, u64)>,
    policy: nursery::Policy,
    work: Work,
    nursery_bytes: usize,
    since_full: usize,
    next_slice: usize,
    last_live: usize,
    stats: GcStats,
    config: GcConfig,
}

impl Drop for Heap {
    fn drop(&mut self) {
        if !self.config.leak_on_drop && !std::thread::panicking() {
            // TLS destructors must not unwind. A destructor might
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
                available: None,
            });
            self.pools.len() - 1
        });
        self.recent
    }

    #[inline]
    unsafe fn reserve<T: Trace + 'static>(&mut self) -> Slot {
        let layout = Layout::new::<GcBox<T>>();
        if self.nursery_bytes >= self.config.threshold
            || (self.next_slice != 0 && self.nursery_bytes >= self.next_slice)
        {
            self.pause(Self::auto_collect);
        }
        let pool = if layout.size() > page::MAX_PAYLOAD / 2 {
            DEDICATED
        } else {
            self.pool(TypeId::of::<T>())
        };
        let page = match self.pools.get(pool).and_then(|p| p.available) {
            Some(p) => p,
            None => {
                // SAFETY: the caller supplies the layout and matching
                // vtable, and all members of this pool have the same type.
                let p = unsafe { Block::new::<T>(pool, self.pages.len()) };
                self.pages.push(p);
                self.stats.reserved_bytes += p.reserved();
                self.stats.page_allocations = self.stats.page_allocations.saturating_add(1);
                if pool != DEDICATED {
                    self.pools[pool].push(p);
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
            debug_assert_eq!(self.pools[pool].available, Some(page));
            self.pools[pool].available = page.next_free.take();
        }
        self.stats.bytes_allocated += layout.size();
        self.nursery_bytes += layout.size();
        self.since_full = self.since_full.saturating_add(layout.size());
        self.stats.live_objects += 1;
        slot
    }

    #[cold]
    fn auto_collect(&mut self) {
        let budget = self.config.threshold.max(1);
        let old = self.stats.bytes_allocated - self.nursery_bytes - self.stats.survivor_bytes;
        let growth_limit = (self.last_live as f64 / self.config.used_space_ratio) as usize;
        let full = old >= growth_limit.max(self.last_live.saturating_add(budget.saturating_mul(2)))
            || self.since_full
                >= budget
                    .saturating_mul(16)
                    .max(self.last_live.saturating_mul(2));
        // On small heaps the extra nursery scan and incremental barriers
        // cost more than a single pass. Larger heaps get scheduled slices.
        if !self.pending.is_empty()
            || incremental::active()
            || (full
                && self.config.incremental
                && old >= 128 * 1024
                && self.stats.live_objects >= 8192)
        {
            self.step(Budget::new(AUTO_OBJECTS, None), true);
        } else if full {
            self.collect(true);
        } else {
            self.auto_minor();
        }
    }

    // Time only mutator boundaries. One call can include nursery work,
    // incremental marking and pending destructors.
    #[inline]
    fn pause<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> R {
        #[cfg(feature = "profile")]
        let started = Instant::now();
        let result = run(self);
        #[cfg(feature = "profile")]
        {
            self.stats.last_pause = started.elapsed();
            self.stats.max_pause = self.stats.max_pause.max(self.stats.last_pause);
        }
        result
    }

    fn mark_from_roots(&self, full: bool) -> (usize, usize) {
        let _reset = Reset::enter(&WORK, &self.work);
        self.work.borrow_mut().clear();
        let pages = if full { &self.pages } else { &self.nursery };
        for &p in pages {
            let old = if full {
                0
            } else {
                p.occupied.get() & !p.young.get()
            };
            p.prune_roots(!old);
            p.marks.set(old | p.roots.get());
        }
        let mut traced = 0;
        let mut remembered = 0;
        let mut visit = |p: Block, bits: u64| {
            if bits == 0 {
                return;
            }
            traced += bits.count_ones() as usize;
            p.trace_bits(bits);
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
            visit(p, scope & p.roots.get());
        }
        if !full {
            let mut source = DIRTY.get();
            while let Some(p) = source {
                let dirty = p.dirty.get();
                remembered += dirty.count_ones() as usize;
                visit(p, dirty);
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
            self.next_slice = 0;
            if !self.pending.is_empty() {
                self.sweep_step(Budget::drain());
            }
        }
        self.collect_inner(if full {
            Collection::Full
        } else {
            Collection::Minor
        });
        if incremental::active() || !self.pending.is_empty() {
            self.schedule_slice();
        }
    }

    fn complete_major(&mut self, incremental: bool) {
        self.next_slice = 0;
        if incremental {
            self.stats.incremental_collections =
                self.stats.incremental_collections.saturating_add(1);
        }
        self.stats.major_collections = self.stats.major_collections.saturating_add(1);
    }

    fn collect_inner(&mut self, kind: Collection) {
        let full = matches!(kind, Collection::Full | Collection::FinishMark);
        let finishing = kind == Collection::FinishMark;
        // An unwind from tracing cannot leave a partial
        // mark in use by a later minor collection.
        FULL_REQUIRED.set(true);
        #[cfg(feature = "profile")]
        let start = Instant::now();
        let (traced, remembered) = self.mark_from_roots(full && !finishing);
        if finishing {
            for &p in &self.pages {
                p.marks.set(p.marks.get() & !p.white.get());
            }
        }
        self.stats.traced_objects = self.stats.traced_objects.saturating_add(traced);
        self.stats.remembered_objects = self.stats.remembered_objects.saturating_add(remembered);
        #[cfg(feature = "profile")]
        let marked = Instant::now();
        let hold = self.retain_young(kind, remembered, traced);
        // Remove page links before the sweep can free a page. If a young
        // cohort is retained it still needs every old source next time.
        if !hold {
            Self::forget_dirty();
        }
        self.stats.survivor_bytes = 0;
        let panic = if full {
            self.sweep_major(finishing)
        } else {
            self.sweep_young(hold)
        };
        self.nursery_bytes = 0;
        if full {
            self.since_full = 0;
            self.last_live = self.stats.bytes_allocated;
            if self.pending.is_empty() {
                self.complete_major(finishing);
            } else {
                self.schedule_slice();
            }
        } else {
            self.stats.minor_collections = self.stats.minor_collections.saturating_add(1);
        }
        FULL_REQUIRED.set(false);
        #[cfg(feature = "profile")]
        {
            let end = Instant::now();
            self.stats.mark_time += marked - start;
            self.stats.sweep_time += end - marked;
        }
        if let Some(payload) = panic {
            resume_unwind(payload);
        }
    }
}

/// First drain any pending destructors, then synchronously trace and
/// reclaim this thread's heap, including old cycles.
///
/// # Panics
/// Panics on reentry from collection or configuration callbacks.
pub fn force_collect() {
    HEAP.with_borrow_mut(|heap| heap.pause(|h| h.collect(true)));
}

/// Collect the nursery, promoting survivors. Garbage in the old generation
/// may remain until the next full collection. Normally automatic.
///
/// # Panics
/// Panics on reentry from collection or configuration callbacks.
pub fn collect_young() {
    HEAP.with_borrow_mut(|heap| heap.pause(|h| h.collect(false)));
}

/// Start or advance an incremental major cycle on the calling thread.
/// Returns `true` once the last batch of destructors has completed.
/// Automatic collection also makes progress.
///
/// The positive budget counts objects traced or dropped in this slice,
/// rounded up to a page boundary by at most 63. It does not bound time.
/// A root snapshot and nursery collection are synchronous. A destructor
/// panic drains the remaining queue before unwinding. Individual destructors
/// may take arbitrarily long.
/// Use [`force_collect`] for exact, immediate reachability.
///
/// # Panics
/// Panics for zero budget or reentry during collection or configuration.
pub fn collect_step(budget: usize) -> bool {
    assert!(budget != 0, "zero collection budget");
    run_step(Budget::new(budget, None))
}

/// Advance the current major cycle with a soft time target. Returns `true`
/// after its last destructor. Checks the clock between batches and always
/// makes progress. One page, user code, root snapshotting, a minor collection,
/// or panic recovery can exceed the target.
///
/// # Panics
/// Panics for a zero duration or reentry during collection or configuration.
pub fn collect_step_for(target: std::time::Duration) -> bool {
    assert!(!target.is_zero(), "zero collection duration");
    run_step(Budget::new(usize::MAX, Some(target)))
}

fn run_step(budget: Budget) -> bool {
    HEAP.with_borrow_mut(|heap| heap.pause(|h| h.step(budget, false)))
}

/// Per-thread collection policy. Change it with [configure].
#[derive(Clone, Copy, Debug)]
pub struct GcConfig {
    /// Allocation budget in GcBox bytes between automatic collections.
    pub threshold: usize,
    /// Target live fraction used to schedule major collections.
    pub used_space_ratio: f64,
    /// Schedule incremental majors on larger heaps. Disabling this lets
    /// any active cycle finish. Explicit steps are always available.
    pub incremental: bool,
    /// Skip the last collection at thread exit.
    pub leak_on_drop: bool,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            threshold: 128 * 1024,
            used_space_ratio: 0.7,
            incremental: true,
            leak_on_drop: false,
        }
    }
}

/// Update this thread's collection policy. The ratio must be in (0, 1].
pub fn configure(configurer: impl FnOnce(&mut GcConfig)) {
    HEAP.with_borrow_mut(|heap| {
        let mut config = heap.config;
        configurer(&mut config);
        assert!(config.used_space_ratio > 0.0 && config.used_space_ratio <= 1.0);
        heap.config = config;
    });
}

/// Current gauges and cumulative counters for this thread. Cumulative
/// counts saturate at `usize::MAX`. With `profile`, this includes timings.
/// Byte counts exclude secondary allocations such as Vec buffers.
#[derive(Default, Clone, Copy, Debug)]
pub struct GcStats {
    /// Occupied slot bytes including headers and padding. Pending drops
    /// are accounted for separately.
    pub bytes_allocated: usize,
    /// Completed nursery and major cycles, excluding individual slices.
    pub collections_performed: usize,
    /// Occupied slots, including garbage not yet reclaimed.
    pub live_objects: usize,
    /// Bytes of allocated pages, including vacant slots and page metadata.
    pub reserved_bytes: usize,
    /// Current slot bytes retained for a second nursery traversal.
    pub survivor_bytes: usize,
    /// Cohorts retained for a second nursery traversal.
    pub survivor_cohorts: usize,
    /// Bytes from retained cohorts reclaimed at the next automatic minor.
    pub aged_reclaimed_bytes: usize,
    /// Conservatively promoted high-survival allocation windows.
    pub bulk_promotions: usize,
    /// Bytes promoted without tracing in high-survival allocation windows.
    pub bulk_promoted_bytes: usize,
    /// Cumulative page allocations, including dedicated large objects.
    pub page_allocations: usize,
    /// Incremental old-generation marking slices executed.
    pub mark_slices: usize,
    /// Slices that yielded early after observing the soft time target.
    pub timed_yields: usize,
    /// Deferred destruction slices (including explicit drains).
    pub sweep_slices: usize,
    /// Unreachable payloads awaiting destruction. Excluded
    /// from live_objects, but their pages still count toward reserved_bytes.
    pub pending_drops: usize,
    /// Slot bytes awaiting destruction. Excluded from GcStats::bytes_allocated.
    pub pending_drop_bytes: usize,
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
    /// Slots detached for reclamation.
    pub reclaimed_objects: usize,
    #[cfg(feature = "profile")]
    /// Cumulative marking time, including incremental work and snapshots.
    pub mark_time: std::time::Duration,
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
    /// Longest deferred sweep slice (including explicit drains).
    pub max_sweep_slice: std::time::Duration,
    #[cfg(feature = "profile")]
    /// Longest incremental marking slice, excluding nursery and final cleanup.
    pub max_mark_slice: std::time::Duration,
}

/// Snapshot this thread's allocation and collection counters.
#[must_use]
pub fn stats() -> GcStats {
    HEAP.with_borrow(|heap| {
        let mut stats = heap.stats;
        stats.collections_performed = stats
            .minor_collections
            .saturating_add(stats.major_collections);
        stats
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_statistics_cannot_interrupt_reclamation() {
        // A long-running 32-bit process can reach these counts.
        HEAP.with(|h| {
            let mut h = h.borrow_mut();
            h.stats.page_allocations = usize::MAX;
            h.stats.major_collections = usize::MAX;
            h.stats.reclaimed_objects = usize::MAX;
            h.stats.traced_objects = usize::MAX;
        });
        let live = crate::Gc::new(17u32);
        drop(crate::Gc::new(7u32));
        force_collect();
        assert_eq!(*live, 17);
        drop(live);
        force_collect();
        HEAP.with(|h| {
            let h = h.borrow();
            assert_eq!(stats().collections_performed, usize::MAX);
            assert_eq!(h.stats.reclaimed_objects, usize::MAX);
            assert_eq!(h.stats.reserved_bytes, 0);
            assert_eq!(h.stats.bytes_allocated, 0);
        });
    }
}
