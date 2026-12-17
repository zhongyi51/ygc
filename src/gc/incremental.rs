//! Incremental marking of a snapshot of the old generation.
//!
//! Snapshot roots start gray. Every safe way to take an existing managed
//! edge out of its owner first roots it (including GcCell write borrows).
//! A zero-to-one root transition therefore makes the target gray before it
//! could be hidden from the marker. Already-rooted targets were either in
//! the snapshot or passed that same barrier. A targeted copy from &Gc
//! directly shades its target on insertion. New allocations are excluded
//! from the snapshot and may be collected by intervening nursery cycles.
//!
//! The two bitmaps and page queue here are independent of nursery marks
//! and dirty sources. No raw pointer to a young object survives a slice.

use super::{Block, Budget, Heap, Reset, Slot, AUTO_OBJECTS, EDITING, FULL_REQUIRED};
use std::cell::Cell;
#[cfg(feature = "profile")]
use std::time::Instant;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static SCANNING: Cell<bool> = const { Cell::new(false) };
    // A tail enables FIFO for wide frontiers. When that queue runs
    // dry, retain the stack's locality for the remaining narrow paths.
    static LAST_GRAY: Cell<Option<Block>> = const { Cell::new(None) };
    static GRAY: Cell<Option<Block>> = const { Cell::new(None) };
}

#[inline]
pub(super) fn active() -> bool {
    ACTIVE.get()
}

#[inline]
pub(super) fn scanning() -> bool {
    SCANNING.get()
}

#[inline]
fn enqueue(page: Block, bits: u64) {
    let pending = page.gray.get();
    if pending == 0 {
        debug_assert!(page.next_gray.get().is_none());
        if let Some(tail) = LAST_GRAY.get() {
            tail.next_gray.set(Some(page));
            LAST_GRAY.set(Some(page));
        } else {
            page.next_gray.set(GRAY.replace(Some(page)));
        }
    }
    page.gray.set(pending | bits);
}

#[inline]
pub(super) fn shade(slot: Slot) {
    shade_bits(slot.block(), slot.bit());
}

#[inline]
pub(super) fn shade_bits(page: Block, bits: u64) {
    let white = page.white.get();
    let new = bits & white;
    if new != 0 {
        page.white.set(white & !new);
        enqueue(page, new);
    }
}

fn pop() -> Option<(Block, u64)> {
    let page = GRAY.get()?;
    let next = page.next_gray.take();
    GRAY.set(next);
    if next.is_none() {
        LAST_GRAY.set(None);
    }
    Some((page, page.gray.take()))
}

// A synchronous full collection supersedes even an interrupted slice.
// White bits are read only while active and overwritten by the next start.
pub(super) fn cancel() {
    ACTIVE.set(false);
    while pop().is_some() {}
    debug_assert!(LAST_GRAY.get().is_none());
}

// Visit the original roots in page order. A broad frontier benefits
// from coalescing many edges to a page before scanning it. For a few
// roots (e.g. one owned tree), visiting newly discovered pages first
// keeps related nodes close together. The choice affects order only.
pub(super) fn seed(pages: &[Block]) {
    debug_assert!(GRAY.get().is_none() && LAST_GRAY.get().is_none());
    let mut tail = None;
    let mut sources = 0usize;
    for &p in pages.iter().rev() {
        p.prune_roots(u64::MAX);
        let roots = p.roots.get();
        p.white.set(p.occupied.get() & !roots);
        if roots != 0 {
            debug_assert!(p.gray.get() == 0 && p.next_gray.get().is_none());
            tail.get_or_insert(p);
            sources += 1;
            p.gray.set(roots);
            p.next_gray.set(GRAY.replace(Some(p)));
        }
    }
    if sources >= 8 {
        LAST_GRAY.set(tail);
    }
}

impl Heap {
    pub(super) fn schedule_slice(&mut self) {
        self.schedule_after(AUTO_OBJECTS, false);
    }

    pub(super) fn schedule_after(&mut self, work: usize, expired: bool) {
        // With the default threshold, schedule one unit of major work
        // per eight allocated slot bytes, as with the former 1024/8192.
        let mut distance = (self.config.threshold / 32).clamp(1, 8 * AUTO_OBJECTS);
        if expired {
            // Repay work skipped by a short slice with an earlier next
            // slice. Otherwise a low target can let the heap outgrow GC.
            self.metrics.timed_yields = self.metrics.timed_yields.saturating_add(1);
            distance = (distance * work.min(AUTO_OBJECTS) / AUTO_OBJECTS).max(1);
        }
        self.next_slice = self.nursery_bytes.saturating_add(distance);
    }

    fn start_marking(&mut self) {
        debug_assert!(self.pending.is_empty());
        debug_assert!(!active() && GRAY.get().is_none());
        debug_assert!(self.nursery.is_empty());
        #[cfg(feature = "local-mark")]
        if self.marker.enabled {
            self.marker.begin(&self.pages, &mut self.metrics);
            ACTIVE.set(true);
            return;
        }
        seed(&self.pages);
        ACTIVE.set(true);
    }

    /// A slice is measured in objects, rounded up to the end of a page's
    /// current gray set. No page contributes more than 64 objects at a time.
    pub(super) fn step(&mut self, mut budget: Budget, automatic: bool) -> bool {
        assert!(!EDITING.get(), "collection during an edge edit");
        if FULL_REQUIRED.get() {
            self.collect(true);
            return true;
        }
        if !active() && self.pending.is_empty() {
            // Never include a young cohort in a snapshot.
            self.collect(false);
        } else if self.nursery_bytes >= self.config.threshold {
            if automatic {
                self.auto_minor();
            } else {
                self.collect(false);
            }
        }
        if !self.pending.is_empty() {
            return self.sweep_step(budget);
        }
        FULL_REQUIRED.set(true);
        #[cfg(feature = "profile")]
        let start = Instant::now();
        if !active() {
            self.start_marking();
        }
        let mut visited = 0;
        #[cfg(feature = "local-mark")]
        let waiting = self.marker.advance(
            &self.pages,
            &mut self.metrics,
            &mut budget,
            &mut visited,
            automatic,
        );
        #[cfg(not(feature = "local-mark"))]
        let waiting = false;
        {
            let _reset = Reset::enter(&SCANNING, true);
            while GRAY.get().is_some() && budget.remaining(visited) {
                let Some((page, bits)) = pop() else { break };
                visited += bits.count_ones() as usize;
                page.trace_bits(bits);
            }
        }
        self.metrics.traced_objects = self.metrics.traced_objects.saturating_add(visited);
        self.metrics.mark_slices = self.metrics.mark_slices.saturating_add(1);
        #[cfg(feature = "profile")]
        {
            let elapsed = start.elapsed();
            self.metrics.mark_time += elapsed;
            self.metrics.max_mark_slice = self.metrics.max_mark_slice.max(elapsed);
        }
        FULL_REQUIRED.set(false);
        if !waiting && GRAY.get().is_none() {
            ACTIVE.set(false);
            // No mutator runs between exhaustion of gray and the last
            // nursery scan. Keep all post-snapshot promotions.
            self.collect_inner(super::Collection::FinishMark);
            self.pending.is_empty()
        } else {
            self.schedule_after(visited, budget.expired);
            false
        }
    }
}
