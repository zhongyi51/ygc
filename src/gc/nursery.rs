//! Bounded, non-moving nursery cohorts. Explicit collections always
//! trace their full requested scope. Only allocation-driven decisions
//! can select a second survival test or conservative bulk promotion.

use super::{Heap, DIRTY, EDITING, FULL_REQUIRED};

/// How allocation-triggered collections handle surviving young objects.
/// Explicit collections always trace their full requested scope.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum NurseryPolicy {
    /// Trace each nursery and immediately promote its survivors.
    Eager,
    /// Give a small survivor set one more collection in the nursery.
    #[cfg(feature = "unstable-config")]
    TwoPass,
    /// Adapt promotion to measured survival and cross-generation writes.
    #[default]
    Adaptive,
}

#[derive(Default)]
pub(super) struct Policy {
    pub(super) mode: NurseryPolicy,
    bulk_remaining: u8,
    cooldown: u8,
    // Bitmaps correspond to the retained prefix of Heap::nursery.
    // They are only used for feedback, never for liveness.
    pub(super) survivors: Vec<u64>,
}

impl Policy {
    pub(super) fn reset(&mut self) {
        self.bulk_remaining = 0;
        self.survivors.clear();
    }

    // If fewer than a quarter of the retained bytes died, stop paying
    // for the extra traversal. Probe again after a change of workload.
    pub(super) fn feedback(&mut self, bytes: usize, reclaimed: usize) {
        if self.mode == NurseryPolicy::Adaptive && reclaimed < bytes.div_ceil(4) {
            self.cooldown = 32;
        }
    }

    pub(super) fn sample(
        &mut self,
        bytes: usize,
        survivors: usize,
        remembered: usize,
        traced: usize,
        already_aged: bool,
    ) -> bool {
        self.reset();
        if already_aged || bytes == 0 || self.mode == NurseryPolicy::Eager {
            return false;
        }
        if self.mode == NurseryPolicy::Adaptive && remembered != 0 && survivors >= bytes - bytes / 8
        {
            self.bulk_remaining = 3;
        }
        if self.mode == NurseryPolicy::Adaptive && self.cooldown != 0 {
            self.cooldown -= 1;
            return false;
        }
        // A tiny cohort can save at most a small fraction of a window,
        // yet would keep the entire remembered set for one extra pass.
        if self.mode == NurseryPolicy::Adaptive && remembered > traced - remembered {
            // More old sources than young visits: keeping the remembered
            // set can be more expensive than the entire survivor set.
            return false;
        }
        let floor = if self.mode == NurseryPolicy::Adaptive {
            bytes / 64
        } else {
            0
        };
        survivors > floor && survivors <= bytes / 4
    }
}

impl Heap {
    // A conservative nursery may simply keep every slot. The nursery
    // starts empty at the old snapshot. During marking, all post-snapshot
    // objects are already protected from that snapshot and every new
    // edge to a snapshot object has gone through the shade barrier.
    // Promoting the *whole* nursery leaves no old-to-young edge.
    fn can_promote_all(&self) -> bool {
        let eligible = self.policy.bulk_remaining > 0
            && self.metrics.survivor_bytes == 0
            && self.nursery_bytes <= self.config.threshold.saturating_mul(2)
            && DIRTY.get().is_some()
            && !self.nursery.is_empty();
        #[cfg(ygc_legacy)]
        let eligible = eligible && self.nursery.iter().all(|p| !p.needs_finalize);
        eligible
    }

    pub(super) fn auto_minor(&mut self) {
        assert!(!EDITING.get(), "collection during an edge edit");
        if FULL_REQUIRED.get() {
            self.collect(true);
        } else if self.can_promote_all() {
            #[cfg(feature = "profile")]
            let start = std::time::Instant::now();
            for p in self.nursery.drain(..) {
                p.marks.set(p.occupied.get());
                p.young.set(0);
            }
            Self::forget_dirty();
            self.metrics.bulk_promotions = self.metrics.bulk_promotions.saturating_add(1);
            self.metrics.bulk_promoted_bytes = self
                .metrics
                .bulk_promoted_bytes
                .saturating_add(self.nursery_bytes);
            self.nursery_bytes = 0;
            self.policy.bulk_remaining -= 1;
            #[cfg(feature = "profile")]
            {
                self.metrics.sweep_time += start.elapsed();
            }
        } else {
            self.collect_inner(super::Collection::AutoMinor);
        }
    }
}
