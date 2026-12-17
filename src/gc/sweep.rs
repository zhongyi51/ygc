//! Reclamation after the last chance for resurrection.
//!
//! A pending page stays in Heap::pages so its allocation, index and all
//! surviving slots remain valid. Its occupied bitmap describes ONLY the
//! survivors. The extra mask in the queue owns the remaining initialized
//! payloads. No pending page is in an allocation pool or nursery. Thus no
//! slot can be reused during a drop, even if a minor cycle intervenes.
//! Only the owning thread runs destructors. A new full traversal always
//! drains the queue first.

use super::{Block, Budget, GcMetrics, GcStats, Heap, Reset, DEDICATED, DROPPING};
use std::any::Any;
use std::collections::VecDeque;
use std::mem;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
#[cfg(feature = "profile")]
use std::time::Instant;

type Failure = Option<Box<dyn Any + Send>>;

#[derive(Default)]
pub(super) struct Pending(VecDeque<(Block, u64)>);

impl Pending {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn account(p: Block, dead: u64, stats: &mut GcStats, metrics: &mut GcMetrics) -> usize {
    let count = dead.count_ones() as usize;
    stats.bytes_allocated -= count * p.stride;
    metrics.live_objects -= count;
    metrics.reclaimed_objects = metrics.reclaimed_objects.saturating_add(count);
    count
}

// The caller owns all listed payloads and will not visit any again. Do
// not let even a panicking destructor strand a partly dropped page.
fn destroy(p: Block, mut dead: u64, failure: &mut Failure) {
    debug_assert!(!super::finalizer_safe());
    while dead != 0 {
        let i = dead.trailing_zeros();
        dead &= dead - 1;
        let result = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: finalization and any remark completed before detaching
            // these initialized slots. No live edge reaches a detached slot.
            unsafe { p.drop_data(i) }
        }));
        if let Err(payload) = result {
            if failure.is_some() {
                // Dropping a second panic payload could itself panic.
                mem::forget(payload);
            } else {
                *failure = Some(payload);
            }
        }
    }
}

impl Heap {
    // Called with marking complete and no dirty links. Synchronous full
    // collections can run destructors in place. Incremental majors keep a
    // batch of *whole* pages out of circulation until their drops run.
    pub(super) fn sweep_major(&mut self, defer: bool) -> Failure {
        debug_assert!(self.pending.is_empty());
        if defer {
            self.pending.0.reserve(self.pages.len());
        }
        self.nursery.clear();
        for pool in &mut self.pools {
            pool.available = None;
        }
        let _guard = Reset::enter(&DROPPING, true);
        let mut failure = None;
        let mut index = 0;
        self.pages.retain(|&p| {
            // All heads were cleared. Do not follow the old link, which
            // may name a page already retired by this very traversal.
            p.next_free.set(None);
            let live = p.marks.get();
            let dead = p.occupied.get() & !live;
            debug_assert_eq!(live & !p.occupied.get(), 0);
            debug_assert_eq!(p.roots.get() & !live, 0);
            p.young.set(0);
            p.occupied.set(live);
            if dead != 0 {
                let count = account(p, dead, &mut self.stats, &mut self.metrics);
                if p.needs_drop {
                    if defer {
                        self.pending.0.push_back((p, dead));
                        self.metrics.pending_drops += count;
                        self.metrics.pending_drop_bytes += count * p.stride;
                    } else {
                        destroy(p, dead, &mut failure);
                    }
                }
            }
            // Do not recycle even the vacant portion of a queued page.
            let queued = defer && dead != 0 && p.needs_drop;
            if !queued {
                if live == 0 {
                    self.metrics.reserved_bytes -= p.reserved();
                    #[cfg(feature = "concurrent")]
                    self.marker.retire(p);
                    // SAFETY: no root, pool, queue or nursery references this page.
                    unsafe { p.free() };
                    return false;
                }
                if p.pool != DEDICATED && !p.is_full() {
                    self.pools[p.pool].push(p);
                }
            }
            p.index.set(index);
            index += 1;
            true
        });
        failure
    }

    pub(super) fn sweep_young(&mut self, hold: bool) -> Failure {
        let _guard = Reset::enter(&DROPPING, true);
        let mut failure = None;
        let mut retained = 0;
        for i in 0..self.nursery.len() {
            let p = self.nursery[i];
            let live = p.marks.get();
            let dead = p.occupied.get() & !live;
            let survivors = if hold { p.young.get() & live } else { 0 };
            p.young.set(survivors);
            if survivors != 0 {
                self.policy.survivors.push(survivors);
                self.nursery[retained] = p;
                retained += 1;
                self.metrics.survivor_bytes += survivors.count_ones() as usize * p.stride;
            }
            if dead == 0 {
                continue;
            }
            account(p, dead, &mut self.stats, &mut self.metrics);
            if p.needs_drop {
                destroy(p, dead, &mut failure);
            }
            debug_assert_eq!(p.roots.get() & !live, 0);
            let was_full = p.is_full();
            p.occupied.set(live);
            if p.pool != DEDICATED && was_full {
                self.pools[p.pool].push(p);
            }
            if p.pool == DEDICATED {
                // This young one-slot page has never been in a pool.
                self.retire(p);
            }
        }
        self.nursery.truncate(retained);
        if retained != 0 {
            self.metrics.survivor_cohorts = self.metrics.survivor_cohorts.saturating_add(1);
        }
        failure
    }

    // All owners except Heap::pages must have detached the block, or (in
    // sweep_young) be strictly behind the nursery cursor and never read again.
    fn retire(&mut self, p: Block) {
        let index = p.index.get();
        let removed = self.pages.swap_remove(index);
        debug_assert_eq!(p, removed);
        if let Some(moved) = self.pages.get(index) {
            moved.index.set(index);
        }
        self.metrics.reserved_bytes -= p.reserved();
        #[cfg(feature = "concurrent")]
        self.marker.retire(p);
        // SAFETY: no initialized payload, work, dirty or usable pool link.
        unsafe { p.free() };
    }

    // Never clear DIRTY here. A survivor on the page may have acquired a
    // new nursery edge while the application ran between sweep slices.
    pub(super) fn sweep_step(&mut self, mut budget: Budget) -> bool {
        debug_assert!(!self.pending.is_empty());
        #[cfg(feature = "profile")]
        let start = Instant::now();
        let _guard = Reset::enter(&DROPPING, true);
        let mut failure = None;
        let mut dropped = 0;
        while failure.is_some() || budget.remaining(dropped) {
            let Some((p, dead)) = self.pending.0.pop_front() else {
                break;
            };
            let count = dead.count_ones() as usize;
            dropped += count;
            destroy(p, dead, &mut failure);
            self.metrics.pending_drops -= count;
            self.metrics.pending_drop_bytes -= count * p.stride;
            if p.occupied.get() == 0 {
                self.retire(p);
            } else if p.pool != DEDICATED {
                debug_assert!(!p.is_full());
                self.pools[p.pool].push(p);
            }
        }
        self.metrics.sweep_slices = self.metrics.sweep_slices.saturating_add(1);
        let done = self.pending.is_empty();
        if done {
            self.complete_major(true);
        } else {
            self.schedule_after(dropped, budget.expired);
        }
        #[cfg(feature = "profile")]
        {
            let elapsed = start.elapsed();
            self.metrics.sweep_time += elapsed;
            self.metrics.max_sweep_slice = self.metrics.max_sweep_slice.max(elapsed);
            self.record_pause(elapsed);
        }
        if let Some(payload) = failure {
            resume_unwind(payload);
        }
        done
    }
}
