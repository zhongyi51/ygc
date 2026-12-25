//! Opt-in concurrent marking on immutable adjacency snapshots.
//!
//! The owner records a page only if it is new, changed, or had slots
//! removed. Page IDs stay stable across Heap::pages swap-removals. A job
//! holds Arc copies of integer adjacency data only. All raw storage,
//! mutation, root handling, finalization and destruction remain local.

#![forbid(unsafe_code)]

use super::worker::mailbox::TryRecvError;
use super::worker::{Graph, Rows, Ticket, Worker};
use super::{incremental, Block, Budget, GcMetrics, Heap, Reset, Slot, EDITING, HEAP};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

thread_local! {
    static RECORDING: Cell<bool> = const { Cell::new(false) };
    static TARGETS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
pub(super) struct PageCache {
    id: Cell<Option<usize>>,
    snapshot: Cell<u64>,
    changed: Cell<bool>,
}

impl PageCache {
    #[inline]
    pub(super) fn invalidate(&self) {
        self.changed.set(true);
    }
}

#[inline]
pub(crate) fn changed(owner: Option<Slot>) {
    if let Some(slot) = owner {
        slot.block().cache.invalidate();
    }
}

// Called by Gc::trace. Post-snapshot allocations are not in this graph.
// Any modified row pointing outside it is invalidated for the next job.
#[inline]
pub(super) fn record(slot: Slot) -> bool {
    if !RECORDING.get() {
        return false;
    }
    let page = slot.block();
    let bit = slot.bit();
    if page.cache.snapshot.get() & bit != 0 {
        let id = page.cache.id.get().expect("snapshot page has an ID");
        TARGETS.with_borrow_mut(|v| v.push(id * 64 + bit.trailing_zeros() as usize));
    }
    true
}

fn capture(p: Block) -> Rows {
    let _reset = Reset::enter(&RECORDING, true);
    let occupied = p.cache.snapshot.get();
    let mut starts = [0; 65];
    TARGETS.with_borrow_mut(Vec::clear);
    for i in 0..64 {
        if occupied & (1 << i) != 0 {
            p.trace_bits(1 << i);
        }
        starts[i + 1] = TARGETS.with_borrow(Vec::len);
    }
    Rows {
        occupied,
        starts,
        targets: TARGETS.take().into_boxed_slice(),
    }
}

#[derive(Default)]
pub(super) struct Marker {
    pub(super) enabled: bool,
    graph: Graph,
    free: Vec<usize>,
    roots: Vec<u64>,
    // Snapshot pages occupy the original prefix through this mark.
    // Nursery retirements can move only post-snapshot pages.
    count: usize,
    cursor: usize,
    polls: usize,
    ticket: Option<Ticket>,
    worker: Option<Worker>,
}

impl Marker {
    pub(super) fn cancel(&mut self) {
        self.ticket.take();
        self.count = 0;
        self.roots.clear();
    }

    fn clear_ids(&mut self) {
        debug_assert_eq!(self.count, 0);
        self.graph = Vec::new();
        self.roots = Vec::new();
        self.free = Vec::new();
    }

    pub(super) fn retire(&mut self, p: Block) {
        if let Some(id) = p.cache.id.take() {
            // A page in the snapshot cannot be reclaimed by a nursery scan.
            debug_assert_eq!(self.count, 0);
            self.graph[id] = None;
            if self.free.len() + 1 == self.graph.len() {
                self.clear_ids();
            } else {
                self.free.push(id);
            }
        }
    }

    pub(super) fn begin(&mut self, pages: &[Block], metrics: &mut GcMetrics) {
        debug_assert_eq!(self.count, 0);
        // Avoid copying bitmaps sized for a historical peak into
        // every subsequent job. Changing an ID invalidates all rows
        // that might point to it. No ticket can survive this reset.
        if self.graph.len() > pages.len().saturating_mul(4).max(256) {
            for &p in pages {
                p.cache.id.set(None);
                p.cache.snapshot.set(0);
            }
            self.clear_ids();
        }
        self.cursor = 0;
        self.polls = 0;
        self.count = pages.len();
        self.roots.resize(self.graph.len(), 0);
        let (mut populated, mut changed) = (0usize, 0usize);
        for &p in pages {
            let id = match p.cache.id.get() {
                Some(id) => id,
                None => {
                    let id = self.free.pop().unwrap_or_else(|| {
                        let id = self.graph.len();
                        assert!(id <= usize::MAX / 64);
                        self.graph.push(None);
                        self.roots.push(0);
                        id
                    });
                    p.cache.id.set(Some(id));
                    id
                }
            };
            p.prune_roots(u64::MAX);
            let occupied = p.occupied.get();
            // Invalidate before clearing the change bit, so a panic or
            // cancellation half-way through capture cannot bless stale rows.
            let invalid = p.cache.changed.replace(false) || p.cache.snapshot.get() != occupied;
            if invalid {
                self.graph[id] = None;
            }
            if occupied != 0 {
                populated += 1;
                changed += usize::from(invalid);
            }
            p.cache.snapshot.set(occupied);
            p.white.set(occupied);
            self.roots[id] = p.roots.get();
        }
        // Re-encoding most of a changing graph can cost more than tracing
        // its live part locally. Count actual changes since the previous
        // snapshot, not cache misses (otherwise a bypass would perpetuate
        // itself even after the workload becomes read-only). Include new
        // allocations, but ignore empty pages recycled by the nursery.
        if populated >= 64 && changed > populated / 4 {
            // No user code has run since begin. Use the same root
            // queue as an ordinary local traversal.
            metrics.concurrent_skipped = metrics.concurrent_skipped.saturating_add(1);
            self.cancel();
            incremental::seed(pages);
        }
    }

    fn merge(
        &mut self,
        pages: &[Block],
        metrics: &mut GcMetrics,
        result: super::worker::ResultSet,
    ) {
        for &p in &pages[..self.count] {
            let marked = result.live[p.cache.id.get().unwrap()];
            debug_assert_eq!(marked & !p.cache.snapshot.get(), 0);
            p.white.set(p.white.get() & !marked);
        }
        metrics.concurrent_marks = metrics.concurrent_marks.saturating_add(1);
        metrics.concurrent_visits = metrics.concurrent_visits.saturating_add(result.visits);
        self.cancel();
    }

    fn replay(&mut self, pages: &[Block]) {
        // Replay the original roots, retaining all local barrier work.
        // Every snapshot slot stays allocated until this traversal ends.
        for &p in &pages[..self.count] {
            let bits = self.roots[p.cache.id.get().unwrap()];
            incremental::shade_bits(p, bits);
        }
        self.cancel();
    }

    fn fallback(&mut self, pages: &[Block], metrics: &mut GcMetrics) {
        metrics.concurrent_fallbacks = metrics.concurrent_fallbacks.saturating_add(1);
        self.replay(pages);
    }

    // Return true while the owner still needs to capture or poll this
    // snapshot. The local barrier queue can advance in parallel.
    pub(super) fn advance(
        &mut self,
        pages: &[Block],
        metrics: &mut GcMetrics,
        budget: &mut Budget,
        visited: &mut usize,
        automatic: bool,
    ) -> bool {
        if self.count == 0 {
            return false;
        }
        while self.cursor < self.count {
            let p = pages[self.cursor];
            let id = p.cache.id.get().unwrap();
            if self.graph[id].is_none() {
                if !budget.remaining(*visited) {
                    return true;
                }
                let rows = capture(p);
                *visited += rows.occupied.count_ones() as usize;
                self.graph[id] = Some(Arc::new(rows));
                metrics.captured_pages = metrics.captured_pages.saturating_add(1);
            } else {
                metrics.cached_pages = metrics.cached_pages.saturating_add(1);
            }
            self.cursor += 1;
        }
        if self.ticket.is_none() {
            if self.worker.is_none() {
                self.worker = Worker::start();
            }
            self.ticket = self
                .worker
                .as_ref()
                .and_then(|w| w.submit(&self.graph, &self.roots));
            if self.ticket.is_none() {
                self.fallback(pages, metrics);
                return false;
            }
            metrics.concurrent_jobs = metrics.concurrent_jobs.saturating_add(1);
            return true;
        }
        match self.ticket.as_ref().unwrap().result.try_recv() {
            Ok(result) => self.merge(pages, metrics, result),
            Err(TryRecvError::Empty) if self.polls < (self.count / 8).max(32) => {
                self.polls += 1;
                if !automatic {
                    // A caller running collect_step in a loop may share
                    // the only available CPU with the marker.
                    std::thread::yield_now();
                }
                return true;
            }
            Err(_) => self.fallback(pages, metrics),
        }
        false
    }
}

impl Heap {
    fn change_marker(&mut self, enabled: bool) {
        assert!(!EDITING.get(), "marker change during an edge edit");
        if self.marker.enabled == enabled {
            return;
        }
        if incremental::active() {
            incremental::cancel();
            self.next_slice = 0;
        }
        if !enabled {
            self.marker.cancel();
            for &p in &self.pages {
                p.cache.id.set(None);
                p.cache.snapshot.set(0);
            }
            self.marker = Marker::default();
        }
        self.marker.enabled = enabled;
    }
}

/// Enable experimental background marking for subsequent incremental
/// majors on this thread. Off by default. Works best with a stable graph.
/// A large, rapidly changing graph can be traced locally for a cycle.
/// The worker receives immutable integer adjacency lists. The owner still
/// visits new or changed pages and executes all user code, including Drop.
///
/// A mode change cancels an in-flight mark. Already detached destructors
/// continue to run on the owner. Disabling also joins the background thread.
/// A synchronous [`crate::force_collect`] always runs locally.
///
/// # Panics
/// Panics on reentry during collection, configuration or an edge edit.
pub fn set_concurrent_marking(enabled: bool) {
    HEAP.with(|heap| heap.borrow_mut().change_marker(enabled));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{collect_step, force_collect, Gc, GcCell};

    #[test]
    #[cfg_attr(miri, ignore = "large sparse ID table")]
    fn shrinking_the_id_table_invalidates_every_related_row() {
        set_concurrent_marking(true);
        let mut objects: Vec<_> = (0..20000).map(Gc::new).collect();
        let kept = Gc::new(GcCell::new(Some(objects.pop().unwrap())));
        force_collect();
        while !collect_step(2048) {}
        while !collect_step(2048) {}
        HEAP.with_borrow(|h| assert!(h.marker.graph.len() > 256));
        drop(objects);
        force_collect();
        while !collect_step(2048) {}
        HEAP.with_borrow(|h| assert_eq!(h.marker.graph.len(), 2));
        assert_eq!(**kept.borrow().as_ref().unwrap(), 19999);
        drop(kept);
        force_collect();
        HEAP.with_borrow(|h| {
            assert_eq!(h.marker.graph.capacity(), 0);
            assert_eq!(h.marker.roots.capacity(), 0);
            assert_eq!(h.marker.free.capacity(), 0);
        });
    }

    // Explicitly exercise each result path, irrespective of OS scheduling.
    #[test]
    fn merging_and_replaying_preserve_the_write_barrier() {
        for replay in [false, true] {
            set_concurrent_marking(true);
            let holder = Gc::new(GcCell::new(None));
            let src = Gc::new(GcCell::new(Some(Gc::new(17u64))));
            force_collect();
            assert!(!collect_step(usize::MAX));
            holder.set_edge(src.borrow().as_ref());
            src.set_edge(None);
            // Directly seed some owner-side work while the job is pending.
            let extra = Gc::new(33u64);
            HEAP.with_borrow_mut(|heap| {
                if replay {
                    heap.marker.fallback(&heap.pages, &mut heap.metrics);
                } else {
                    let ticket = heap.marker.ticket.as_ref().unwrap();
                    let result = ticket.result.recv().unwrap();
                    heap.marker.merge(&heap.pages, &mut heap.metrics, result);
                }
            });
            while !collect_step(1) {}
            assert_eq!(**holder.borrow().as_ref().unwrap(), 17);
            assert_eq!(*extra, 33);
            drop((holder, src, extra));
            force_collect();
            set_concurrent_marking(false);
        }
    }
}
