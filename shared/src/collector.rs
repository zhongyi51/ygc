//! Concurrent generational trial deletion.
//!
//! Pick a cohort, sample incoming strong counts, then scan each owned edge
//! once per source, recording edges into the cohort. The linearization
//! cut for this conservative snapshot is barrier.active.swap(0) under its dirty lock.
//!
//! * At the cut a published count can exceed its sample only after a copy
//!   notification. An in-progress clone still borrows its reachable source.
//! * Every captured edge is still present at the cut, or its source was
//!   invalidated by a writer, in which case all its targets are roots.
//! * Thus a vertex with even one outside handle at the cut is a root.
//!   This includes old -> young edges, omitted cells and borrowed resources.
//! * Tracing from these roots covers every object accessible at the cut.
//!   Later actions can only use already accessible objects. No layout may
//!   run a user destructor with access to the omitted dead set.
//!
//! Two collectors may own disjoint cohorts. The high bit of the index
//! separates their namespaces. A handle into the other cohort is always
//! outside that cohort for the purpose of deciding reachability. Transfers
//! reset survivor indices before publication through a synchronized channel.
//!
//! All dead payloads are destroyed before any dead header is freed. When
//! the entire dead set owns only internal handles and no other resources,
//! the set can instead be forgotten as a unit. Neither path recurses.
use crate::raw::{Owner, OUT};
use crate::trace::Visitor;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// Automatic passes may expand to a full collection as the heap grows.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Collection {
    Auto,
    Young,
    Full,
}

/// Timings are for collector work on the calling or background thread.
/// A background cycle is not a stop-the-world application pause.
#[derive(Default, Copy, Clone, Debug)]
pub struct Report {
    /// Completion sequence, starting at one.
    pub sequence: u64,
    pub full: bool,
    pub explicit: bool,
    pub new_objects: usize,
    pub new_bytes: usize,
    /// An old-only cycle on the secondary thread or the sliced worker.
    pub old_only: bool,
    /// Old-generation slices on a single interleaved worker. For sliced
    /// cycles total only sums active work, excluding interleaved young work.
    pub slices: usize,
    pub max_slice: Duration,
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
    /// Already-destroyed records whose handles were orphaned by unwinding.
    pub quarantined: usize,
    pub quarantined_bytes: usize,
    pub drain: Duration,
    pub scan: Duration,
    pub mark: Duration,
    pub sweep: Duration,
    pub total: Duration,
}

// A ticket is (nonzero epoch, source row). Stale tickets after epoch wrap
// can only retain extra objects; rows outside the current cohort are ignored.
const DOMAIN: usize = 1usize << 31;
#[derive(Default)]
#[repr(align(128))]
struct Barrier {
    active: AtomicU64,
    dirty: Mutex<Vec<u32>>,
}
static BARRIERS: [Barrier; 2] = [const {
    Barrier {
        active: AtomicU64::new(0),
        dirty: Mutex::new(Vec::new()),
    }
}; 2];

#[inline]
pub(crate) fn invalidate(ticket: u64) {
    let epoch = ticket >> 32;
    let source = ticket as u32;
    let barrier = &BARRIERS[(source >> 31) as usize];
    if barrier.active.load(SeqCst) == epoch {
        record_write(barrier, epoch, source & !(DOMAIN as u32));
    }
}

#[cold]
fn record_write(barrier: &Barrier, epoch: u64, row: u32) {
    let mut rows = barrier.dirty.lock();
    if barrier.active.load(SeqCst) == epoch {
        rows.push(row);
    }
}

// Slot number is implicit in the dense array. Reuse the high bit of
// the edge offset (a Vec can never exceed isize::MAX bytes).
const LIVE: usize = 1 << (usize::BITS - 1);
// A Vec<u32> cannot even use the second highest bit for an offset.
const INVALID: usize = LIVE >> 1;
struct Trial {
    remaining: usize,
    end: usize,
}
impl Trial {
    #[inline]
    fn live(&self) -> bool {
        self.end & LIVE != 0
    }
    #[inline]
    fn limit(&self) -> usize {
        self.end & !(LIVE | INVALID)
    }
}

#[derive(Default)]
pub(crate) struct Pass {
    outside: bool,
    trials: Vec<Trial>,
    edges: Vec<u32>,
    gray: Vec<u32>,
    dirty: Vec<u32>,
    pub(crate) busy: usize,
    epoch: u32,
    domain: usize,
}

impl Pass {
    #[inline]
    pub(crate) fn link(&mut self, index: usize) {
        if index != OUT && index >> 31 == self.domain {
            let index = index & !DOMAIN;
            // A moved, invalidated edge can be seen twice. The dirty
            // log protects the targets even when subtraction saturates.
            let trial = &mut self.trials[index];
            trial.remaining = trial.remaining.saturating_sub(1);
            self.edges.push(index as u32);
        } else {
            // Even an old-generation target needs its normal decrement.
            self.outside = true;
        }
    }

    #[inline]
    fn range(&self, row: usize) -> std::ops::Range<usize> {
        let start = if row == 0 {
            0
        } else {
            self.trials[row - 1].limit()
        };
        start..self.trials[row].limit()
    }

    #[inline]
    fn shade(&mut self, index: u32) {
        let trial = &mut self.trials[index as usize];
        if !trial.live() {
            trial.end |= LIVE;
            self.gray.push(index);
        }
    }

    fn prepare(&mut self, cohort: &[Owner]) {
        assert!(cohort.len() < DOMAIN, "too many allocations for one scan");
        self.trials.clear();
        self.trials.reserve(cohort.len());
        self.edges.clear();
        self.busy = 0;
        self.outside = false;
    }

    fn sample(&mut self, cohort: &[Owner]) {
        let tag = self.domain * DOMAIN;
        // Install a watch before sampling each count. Amortize one SC
        // fence over a group small enough to revisit the same hot headers.
        // A clone increment ordered before the count load is included.
        // Otherwise its SC flag check follows our fence, so it cannot
        // observe an inactive flag from before the relaxed arming store.
        // It sets the flag (or observes it already set) before returning.
        // A copy still in progress at the cut has a live borrowed source.
        for group in cohort.chunks(128) {
            for (i, owner) in group.iter().enumerate() {
                owner.set_index((self.trials.len() + i) | tag);
            }
            std::sync::atomic::fence(SeqCst);
            for owner in group {
                self.trials.push(Trial {
                    remaining: owner.sample(),
                    end: 0,
                });
            }
        }
    }

    fn open(&mut self) {
        let barrier = &BARRIERS[self.domain];
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let epoch = u64::from(self.epoch);
        barrier.active.store(epoch, SeqCst);
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Sampled);
    }

    fn inspect(&mut self, start: usize, cohort: &[Owner]) {
        let tag = self.domain * DOMAIN;
        let epoch = u64::from(self.epoch);
        for (offset, owner) in cohort.iter().enumerate() {
            let i = start + offset;
            owner.trace(&mut Visitor {
                pass: self,
                ticket: (epoch << 32) | ((i | tag) as u64),
            });
            self.trials[i].end = self.edges.len();
            #[cfg(test)]
            crate::hooks::at(crate::hooks::Phase::AfterRow(i));
        }
    }

    fn cut(&mut self, report: &mut Report) {
        let barrier = &BARRIERS[self.domain];
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Scanned);
        self.dirty.clear();
        {
            let mut dirt = barrier.dirty.lock();
            barrier.active.swap(0, SeqCst);
            std::mem::swap(&mut *dirt, &mut self.dirty);
        }
        #[cfg(test)]
        crate::hooks::at(crate::hooks::Phase::Cut);
        report.invalidations = self.dirty.len();
        report.busy = self.busy;
        report.edges = self.edges.len();
    }

    fn scan(&mut self, cohort: &[Owner], report: &mut Report) {
        self.prepare(cohort);
        self.sample(cohort);
        self.open();
        self.inspect(0, cohort);
        self.cut(report);
    }

    fn protect_dirty(&mut self, rows: std::ops::Range<usize>) {
        // An invalidated row could contain handles which have since moved
        // out of the cohort (or were counted a second time). Undo *all*
        // effects conservatively by rooting each of these targets.
        for j in rows {
            let row = self.dirty[j] as usize;
            if row < self.trials.len() && self.trials[row].end & INVALID == 0 {
                // Multiple mutated cells may share one very large row.
                self.trials[row].end |= INVALID;
                for k in self.range(row) {
                    self.shade(self.edges[k]);
                }
            }
        }
    }

    fn roots(&mut self, start: usize, cohort: &[Owner], report: &mut Report) {
        for (offset, owner) in cohort.iter().enumerate() {
            let i = start + offset;
            let trial = &self.trials[i];
            let added = owner.added();
            report.added += added as usize;
            if added || trial.remaining != 0 {
                self.shade(i as u32);
            }
        }
        report.roots = self.gray.len();
    }

    #[inline]
    fn propagate(&mut self, limit: usize) {
        for _ in 0..limit {
            let Some(i) = self.gray.pop() else { break };
            for k in self.range(i as usize) {
                self.shade(self.edges[k]);
            }
        }
    }

    // The root proof excludes edges *into* the dead set. To elide the
    // corresponding decrements we must also prove no edge goes *out*.
    // The row numbers and live bits remain valid after partitioning.
    fn closed(&self, dead: &[Owner], report: &Report) -> bool {
        if self.outside || self.busy != 0 || !self.dirty.is_empty() || dead.is_empty() {
            return false;
        }
        if !dead.iter().all(Owner::edge_drop_only) {
            return false;
        }
        report.roots == 0
            || self.trials.iter().enumerate().all(|(row, trial)| {
                trial.live()
                    || self.edges[self.range(row)]
                        .iter()
                        .all(|&to| !self.trials[to as usize].live())
            })
    }

    // The optimized path does not run the usual zero-after-drop check.
    // In debug and Miri builds require the exact stronger invariant: each
    // remaining count is explained by an edge from another dead row.
    #[cfg(debug_assertions)]
    fn check_closed(&self, dead: &[Owner]) {
        let mut internal = vec![0usize; self.trials.len()];
        for (i, row) in self.trials.iter().enumerate() {
            if !row.live() {
                for &to in &self.edges[self.range(i)] {
                    assert!(!self.trials[to as usize].live());
                    internal[to as usize] += 1;
                }
            }
        }
        let mut owners = dead.iter();
        for (trial, n) in self.trials.iter().zip(internal) {
            if !trial.live() {
                assert_eq!(owners.next().unwrap().sample(), n);
            }
        }
        assert!(owners.next().is_none());
    }

    fn mark(&mut self, cohort: &[Owner], report: &mut Report) {
        self.protect_dirty(0..self.dirty.len());
        self.roots(0, cohort, report);
        if self.gray.len() == cohort.len() || self.edges.is_empty() {
            // All vertices are live, or there are no edges to follow.
            self.gray.clear();
        } else {
            self.propagate(cohort.len());
        }
        debug_assert!(self.gray.is_empty());
    }
}

#[derive(Default)]
pub(crate) struct Heap {
    pass: Pass,
    recycle: crate::pool::Recycle,
    old: Vec<Owner>,
    dead: Vec<Owner>,
    // These headers can never be scanned, destroyed again or reused.
    quarantine: Vec<Owner>,
    pub(crate) new: Vec<Owner>,
    pub(crate) bytes: usize,
    last_full: usize,
    churn: usize,
}

pub(crate) struct Generation {
    entries: Vec<Owner>,
    bytes: usize,
}

impl Heap {
    pub(crate) fn due(&self, min_growth: usize) -> bool {
        !self.old.is_empty()
            && (self.bytes.saturating_sub(self.last_full) >= min_growth.max(self.last_full / 2)
                || self.churn >= min_growth.max(self.last_full).saturating_mul(8))
    }

    pub(crate) fn detach(&mut self) -> Generation {
        self.churn = 0;
        self.last_full = 0;
        Generation {
            entries: std::mem::take(&mut self.old),
            bytes: std::mem::take(&mut self.bytes),
        }
    }
    pub(crate) fn merge(&mut self, mut old: Generation) {
        self.bytes += old.bytes;
        self.last_full = old.bytes;
        if old.entries.len() > self.old.len() {
            std::mem::swap(&mut old.entries, &mut self.old);
        }
        self.old.append(&mut old.entries);
    }
    /// Entry point used only by the single secondary worker.
    pub(crate) fn old_pass(&mut self, old: Generation) -> (Generation, Report) {
        self.pass.domain = 1;
        self.recycle.domain = 1;
        let start = Instant::now();
        let mut report = Report {
            old_only: true,
            ..Report::default()
        };
        self.merge(old);
        self.collect(Collection::Full, 0, 0, &mut report);
        report.total = start.elapsed();
        (self.detach(), report)
    }

    pub(crate) fn collect(
        &mut self,
        kind: Collection,
        min_growth: usize,
        bytes: usize,
        report: &mut Report,
    ) {
        // Growth means retained old bytes, not one transient allocation
        // burst. A churn limit still rechecks graphs that ceased to be live.
        self.churn = self.churn.saturating_add(bytes);
        let full = match kind {
            Collection::Auto => self.due(min_growth),
            Collection::Young => false,
            Collection::Full => true,
        };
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
        if report.roots == 0 && !cohort.is_empty() {
            // Dirty targets and copies count as roots too. With
            // none present, the whole snapshot goes to the normal two-phase
            // destructor and retirement path, in the original order.
            debug_assert!(self.dead.is_empty());
            std::mem::swap(cohort, &mut self.dead);
            report.reclaimed_bytes = if full { self.bytes } else { bytes };
        } else {
            for (owner, trial) in cohort.drain(..).zip(&self.pass.trials) {
                if trial.live() {
                    owner.set_index(OUT);
                    self.old.push(owner);
                } else {
                    report.reclaimed_bytes += owner.bytes();
                    self.dead.push(owner);
                }
            }
        }
        report.reclaimed = self.dead.len();
        report.retained = report.examined - report.reclaimed;
        self.bytes -= report.reclaimed_bytes;
        if full {
            self.last_full = self.bytes;
        }

        if self.pass.closed(&self.dead, report) {
            #[cfg(debug_assertions)]
            self.pass.check_closed(&self.dead);
            #[cfg(test)]
            crate::hooks::at(crate::hooks::Phase::Closed);
            // SAFETY: the cut makes every dead payload inaccessible. The
            // closed-set check covers every outgoing handle (including any
            // in a mutable field), and no resource or user Drop is omitted.
            // Forget the entire set before returning the first slot.
            for owner in self.dead.drain(..) {
                unsafe { owner.release_closed(&mut self.recycle) };
            }
        } else {
            destroy(&self.dead, report);
            for owner in self.dead.drain(..) {
                release(owner, &mut self.recycle, &mut self.quarantine, report);
            }
        }
        self.recycle.flush();
        if full {
            self.trim();
        }
        report.sweep = sweep.elapsed();
    }

    fn trim(&mut self) {
        // Avoid retaining a one-off full-heap high-water mark after the
        // application has released all roots. Keep small hot buffers.
        if self.old.is_empty() {
            fn trim<T>(v: &mut Vec<T>) {
                if v.capacity().saturating_mul(std::mem::size_of::<T>()) > 1024 * 1024 {
                    *v = Vec::new();
                }
            }
            trim(&mut self.pass.trials);
            trim(&mut self.pass.edges);
            trim(&mut self.pass.gray);
            trim(&mut self.pass.dirty);
            trim(&mut self.dead);
            trim(&mut self.new);
            trim(&mut self.old);
        }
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

fn destroy(dead: &[Owner], report: &mut Report) {
    for owner in dead {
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
}

fn release(
    owner: Owner,
    recycle: &mut crate::pool::Recycle,
    quarantine: &mut Vec<Owner>,
    report: &mut Report,
) {
    // SAFETY: all dead objects have completed drop glue. Their
    // headers are no longer needed by any reachable object.
    if let Err(orphan) = unsafe { owner.try_release(recycle) } {
        if report.drop_panics == 0 {
            // A nonzero count without any unwinding indicates an
            // internal invariant or unsafe Layout violation.
            std::process::abort();
        }
        // For example, HashMap can abandon the rest of its buckets
        // after a single panicking resource. Those handles are never
        // decremented. Leave the corresponding slot unavailable.
        orphan.set_index(OUT);
        report.quarantined += 1;
        report.quarantined_bytes += orphan.bytes();
        report.reclaimed -= 1;
        report.reclaimed_bytes -= orphan.bytes();
        quarantine.push(orphan);
    }
}

mod slicing;
pub(crate) use slicing::Slicing;
