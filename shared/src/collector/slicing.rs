//! A resumable old-generation scan, alternating with whole nursery batches.
//! Domain 1 stays reserved from the first sample until all dead headers
//! have been retired. A mutator may run between any two calls to advance.
//! A slice bounds rows, not time. One large row or destructor can run long.
use super::{destroy, release, Generation, Heap, Report, OUT};
use std::time::Instant;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Sample,
    Inspect,
    Dirty,
    Roots,
    Propagate,
    Classify,
    Destroy,
    Retire,
}

#[derive(Default)]
pub(crate) struct Slicing {
    heap: Heap,
    phase: Phase,
    pos: usize,
    report: Report,
    promotions: usize,
}

impl Slicing {
    pub(crate) fn active(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub(crate) fn start(&mut self, generation: Generation) {
        debug_assert!(!self.active());
        debug_assert!(self.heap.old.is_empty() && self.heap.new.is_empty());
        self.heap.pass.domain = 1;
        self.heap.recycle.domain = 1;
        self.heap.new = generation.entries;
        self.heap.bytes = generation.bytes;
        self.report = Report {
            full: true,
            old_only: true,
            examined: self.heap.new.len(),
            ..Report::default()
        };
        self.promotions = 0;
        self.phase = Phase::Sample;
        self.pos = 0;
    }

    /// An old record costs about six rows across all phases. Earn one
    /// promotion per ten rows of old progress, carrying unused credit into
    /// later nursery batches. Without this feedback a busy nursery can
    /// promote more objects than the old scan can ever service.
    pub(crate) fn grant(&mut self, rows: usize, ceiling: usize) -> usize {
        self.promotions = self
            .promotions
            .saturating_add((rows / 10).max(1))
            .min(ceiling);
        self.promotions
    }

    pub(crate) fn charge(&mut self, retained: usize) {
        self.promotions -= retained;
    }

    pub(crate) fn advance(&mut self, limit: usize) -> Option<(Generation, Report)> {
        use Phase::*;
        debug_assert_ne!(limit, 0);
        let before = Instant::now();
        let h = &mut self.heap;
        let pass = &mut h.pass;
        let report = &mut self.report;
        let phase = self.phase;
        let from = self.pos;
        let size = match phase {
            Dirty => pass.dirty.len(),
            Destroy | Retire => h.dead.len(),
            _ => h.new.len(),
        };
        let end = size.min(from.saturating_add(limit));
        let mut next = match phase {
            Idle => unreachable!(),
            Sample => {
                if from == 0 {
                    pass.prepare(&h.new);
                }
                pass.sample(&h.new[from..end]);
                if end == size {
                    pass.open();
                }
                Inspect
            }
            Inspect => {
                pass.inspect(from, &h.new[from..end]);
                if end == size {
                    pass.cut(report);
                }
                if pass.dirty.is_empty() {
                    Roots
                } else {
                    Dirty
                }
            }
            Dirty => {
                pass.protect_dirty(from..end);
                Roots
            }
            Roots => {
                pass.roots(from, &h.new[from..end], report);
                if pass.gray.is_empty() {
                    Classify
                } else {
                    Propagate
                }
            }
            Propagate => {
                pass.propagate(limit);
                if pass.gray.is_empty() {
                    Classify
                } else {
                    Propagate
                }
            }
            Classify => {
                // Reverse drain leaves all remaining original indices stable.
                let split = size - size.min(limit);
                for (owner, trial) in h.new.drain(split..).zip(&pass.trials[split..size]) {
                    if trial.live() {
                        owner.set_index(OUT);
                        h.old.push(owner);
                    } else {
                        report.reclaimed_bytes += owner.bytes();
                        h.dead.push(owner);
                    }
                }
                if h.new.is_empty() {
                    report.reclaimed = h.dead.len();
                    report.retained = h.old.len();
                    h.bytes -= report.reclaimed_bytes;
                    if h.dead.is_empty() {
                        Idle
                    } else {
                        Destroy
                    }
                } else {
                    Classify
                }
            }
            Destroy => {
                destroy(&h.dead[from..end], report);
                Retire
            }
            Retire => {
                // The previous phase completed for the *entire* cohort.
                for owner in h.dead.drain(size.saturating_sub(limit)..) {
                    release(owner, &mut h.recycle, &mut h.quarantine, report);
                }
                h.recycle.flush();
                if h.dead.is_empty() {
                    Idle
                } else {
                    Retire
                }
            }
        };
        self.pos = 0;
        if matches!(phase, Sample | Inspect | Dirty | Roots | Destroy) && end < size {
            next = phase;
            self.pos = end;
        }
        self.phase = next;
        let result = (next == Idle).then(|| {
            h.trim();
            h.detach()
        });
        let elapsed = before.elapsed();
        report.total += elapsed;
        report.max_slice = report.max_slice.max(elapsed);
        report.slices += 1;
        match phase {
            Idle => unreachable!(),
            Sample | Inspect => report.scan += elapsed,
            Dirty | Roots | Propagate => report.mark += elapsed,
            Classify | Destroy | Retire => report.sweep += elapsed,
        }
        result.map(|g| (g, *report))
    }
}
