//! Concurrent generational trial deletion.
//!
//! Pick a cohort, sample incoming strong counts, then scan each owned edge
//! at most once per source, recording edges into the cohort. The linearization
//! cut for this conservative snapshot is ACTIVE.swap(0) under DIRTY.
//!
//! * At the cut a count cannot exceed the sample unless ADDED is set.
//! * Every captured edge is still present at the cut, or its source was
//!   invalidated by a writer, in which case all its targets are roots.
//! * Thus a vertex with even one outside handle at the cut is a root.
//!   This includes old -> young edges, omitted cells and borrowed resources.
//! * Tracing from these roots covers every object accessible at the cut.
//!   Later actions can only use already accessible objects. No layout may
//!   run a user destructor with access to the omitted dead set.
//!
//! All dead payloads are destroyed before any dead header is freed. This
//! keeps handle decrements safe even on cycles and avoids recursive sweeping.
use crate::raw::{Owner, OUT};
use crate::trace::Visitor;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) use crate::runtime::publish;
#[cfg(feature = "tokio")]
pub use crate::runtime::{collect_async, pace};
pub use crate::runtime::{collect_young, configure, force_collect, stats, Config, Schedule, Stats};

/// Timings are for collector work on the calling or background thread.
/// A background cycle is not a stop-the-world application pause.
#[derive(Default, Copy, Clone, Debug)]
pub struct Report {
    pub full: bool,
    pub examined: usize,
    pub edges: usize,
    pub busy: usize,
    pub invalidations: usize,
    pub added: usize,
    pub roots: usize,
    pub retained: usize,
    pub reclaimed: usize,
    pub reclaimed_bytes: usize,
    pub drop_panics: usize,
    pub drain: Duration,
    pub scan: Duration,
    pub mark: Duration,
    pub sweep: Duration,
    pub total: Duration,
}

// A ticket is (nonzero epoch, source row). Stale tickets after epoch wrap
// can only retain extra objects; rows outside the current cohort are ignored.
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static DIRTY: Mutex<Vec<u32>> = Mutex::new(Vec::new());

#[inline]
pub(crate) fn invalidate(ticket: u64) {
    let epoch = ticket >> 32;
    if ACTIVE.load(SeqCst) == epoch {
        record_write(epoch, ticket as u32);
    }
}

#[cold]
fn record_write(epoch: u64, row: u32) {
    let mut rows = DIRTY.lock().unwrap();
    if ACTIVE.load(SeqCst) == epoch {
        rows.push(row);
    }
}

#[derive(Default, Clone, Copy)]
struct Trial {
    sample: usize,
    incoming: usize,
    end: usize,
    live: bool,
}

#[derive(Default)]
pub(crate) struct Pass {
    trials: Vec<Trial>,
    edges: Vec<u32>,
    gray: Vec<u32>,
    dirty: Vec<u32>,
    pub(crate) busy: usize,
    epoch: u32,
}

impl Pass {
    #[inline]
    pub(crate) fn link(&mut self, index: usize) {
        if index != OUT {
            self.trials[index].incoming += 1;
            self.edges.push(index as u32);
        }
    }

    #[inline]
    fn range(&self, row: usize) -> std::ops::Range<usize> {
        let start = if row == 0 {
            0
        } else {
            self.trials[row - 1].end
        };
        start..self.trials[row].end
    }

    #[inline]
    fn shade(&mut self, index: u32) {
        let trial = &mut self.trials[index as usize];
        if !trial.live {
            trial.live = true;
            self.gray.push(index);
        }
    }

    fn scan(&mut self, cohort: &[Owner], report: &mut Report) {
        assert!(
            cohort.len() <= u32::MAX as usize,
            "too many allocations for one scan"
        );
        self.trials.clear();
        self.trials.reserve(cohort.len());
        self.edges.clear();
        self.busy = 0;
        for (i, owner) in cohort.iter().enumerate() {
            owner.set_index(i);
            self.trials.push(Trial {
                sample: owner.sample(),
                ..Trial::default()
            });
        }
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let epoch = u64::from(self.epoch);
        ACTIVE.store(epoch, SeqCst);
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Sampled);
        for (i, owner) in cohort.iter().enumerate() {
            owner.trace(&mut Visitor {
                pass: self,
                ticket: (epoch << 32) | (i as u64),
            });
            self.trials[i].end = self.edges.len();
        }
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Scanned);
        self.dirty.clear();
        {
            let mut dirt = DIRTY.lock().unwrap();
            ACTIVE.swap(0, SeqCst);
            std::mem::swap(&mut *dirt, &mut self.dirty);
        }
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Cut);
        report.invalidations = self.dirty.len();
        report.busy = self.busy;
        report.edges = self.edges.len();
    }

    fn mark(&mut self, cohort: &[Owner], report: &mut Report) {
        // An invalidated row could contain handles which have since moved
        // out of the cohort (or were counted a second time). Undo *all*
        // effects conservatively by rooting each of these targets.
        for j in 0..self.dirty.len() {
            let row = self.dirty[j] as usize;
            if row < cohort.len() {
                for k in self.range(row) {
                    self.shade(self.edges[k]);
                }
            }
        }
        for (i, owner) in cohort.iter().enumerate() {
            let trial = &self.trials[i];
            let added = owner.added();
            report.added += added as usize;
            if added || trial.sample > trial.incoming {
                self.shade(i as u32);
            }
        }
        report.roots = self.gray.len();
        while let Some(i) = self.gray.pop() {
            for k in self.range(i as usize) {
                self.shade(self.edges[k]);
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Heap {
    pass: Pass,
    recycle: crate::pool::Recycle,
    old: Vec<Owner>,
    dead: Vec<Owner>,
    pub(crate) new: Vec<Owner>,
    pub(crate) bytes: usize,
    last_full: usize,
    churn: usize,
}

impl Heap {
    pub(crate) fn len(&self) -> usize {
        self.old.len()
    }

    pub(crate) fn collect(
        &mut self,
        explicit: Option<bool>,
        min_growth: usize,
        bytes: usize,
        report: &mut Report,
    ) {
        // Growth means retained old bytes, not one transient allocation
        // burst. A churn limit still rechecks graphs that ceased to be live.
        self.churn = self.churn.saturating_add(bytes);
        let full = explicit.unwrap_or_else(|| {
            self.bytes.saturating_sub(self.last_full) >= min_growth.max(self.last_full / 2)
                || self.churn >= min_growth.max(self.last_full).saturating_mul(8)
        });
        self.bytes += bytes;
        if full {
            self.churn = 0;
        }
        report.full = full;
        let start = Instant::now();
        if full {
            // Use whichever backing buffer already has enough capacity.
            if self.old.len() > self.new.len() {
                std::mem::swap(&mut self.old, &mut self.new);
            }
            self.new.append(&mut self.old);
        }
        let cohort = &mut self.new;
        report.examined = cohort.len();
        self.pass.scan(cohort, report);
        report.scan = start.elapsed();
        let mark = Instant::now();
        self.pass.mark(cohort, report);
        report.mark = mark.elapsed();

        let sweep = Instant::now();
        for (owner, trial) in cohort.drain(..).zip(&self.pass.trials) {
            if trial.live {
                owner.set_index(OUT);
                self.old.push(owner);
            } else {
                report.reclaimed_bytes += owner.bytes();
                self.dead.push(owner);
            }
        }
        report.reclaimed = self.dead.len();
        report.retained = report.examined - report.reclaimed;
        self.bytes -= report.reclaimed_bytes;
        if full {
            self.last_full = self.bytes;
        }

        for owner in &self.dead {
            let destroyed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: only unreachable vertices remain in dead. All
                // headers still exist; Layout excludes resurrection of edges.
                unsafe { owner.destroy() };
            }));
            if let Err(panic) = destroyed {
                discard_panic(panic);
                report.drop_panics += 1;
            }
        }
        for owner in self.dead.drain(..) {
            // SAFETY: all dead objects have completed drop glue. Their
            // headers are no longer needed by any reachable object.
            unsafe { owner.release(&mut self.recycle) };
        }
        self.recycle.flush();
        report.sweep = sweep.elapsed();
    }
}

// Preserve normal cleanup of a panic payload. Only a second payload from
// a destructor panicking while discarding the first one is left untouched.
#[cold]
pub(crate) fn discard_panic(payload: Box<dyn std::any::Any + Send>) {
    if let Err(second) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(second);
    }
}
