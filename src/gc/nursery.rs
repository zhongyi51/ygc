//! Bounded, non-moving nursery cohorts. Explicit collections always
//! trace their full requested scope. Only allocation-driven decisions
//! can select a second survival test or conservative bulk promotion.

use super::{Collection, Heap, DIRTY, EDITING, FULL_REQUIRED};

#[derive(Default)]
pub(super) struct Policy {
    bulk_remaining: u8,
    cooldown: u8,
    // Bitmaps correspond to the retained prefix of Heap::nursery.
    // They are only used for feedback, never for liveness.
    pub(super) survivors: Vec<u64>,
}

impl Policy {
    fn reset(&mut self) {
        self.bulk_remaining = 0;
        self.survivors.clear();
    }

    // If fewer than a quarter of the retained bytes died, stop paying
    // for the extra traversal. Probe again after a change of workload.
    fn feedback(&mut self, bytes: usize, reclaimed: usize) {
        if reclaimed < bytes.div_ceil(4) {
            self.cooldown = 32;
        }
    }

    fn sample(&mut self, bytes: usize, survivors: usize, remembered: usize, traced: usize) -> bool {
        self.reset();
        if bytes == 0 {
            return false;
        }
        if remembered != 0 && survivors >= bytes - bytes / 8 {
            self.bulk_remaining = 3;
        }
        if self.cooldown != 0 {
            self.cooldown -= 1;
            return false;
        }
        // A tiny cohort can save at most a small fraction of a window,
        // yet would keep the entire remembered set for one extra pass.
        if remembered > traced - remembered {
            // More old sources than young visits: keeping the remembered
            // set can be more expensive than the entire survivor set.
            return false;
        }
        survivors > bytes / 64 && survivors <= bytes / 4
    }
}

impl Heap {
    // Survivor bitmaps are only feedback for the next automatic minor.
    // Explicit collections always promote survivors. Never keep an aged
    // cohort for a third scan.
    pub(super) fn retain_young(
        &mut self,
        kind: Collection,
        remembered: usize,
        traced: usize,
    ) -> bool {
        if kind != Collection::AutoMinor {
            self.policy.reset();
            return false;
        }

        let aged = self.stats.survivor_bytes;
        if aged != 0 {
            let reclaimed = self
                .policy
                .survivors
                .iter()
                .zip(&self.nursery)
                .map(|(&bits, &p)| (bits & !p.marks.get()).count_ones() as usize * p.stride)
                .sum();
            self.stats.aged_reclaimed_bytes =
                self.stats.aged_reclaimed_bytes.saturating_add(reclaimed);
            self.policy.feedback(aged, reclaimed);
            self.policy.reset();
            return false;
        }

        let freed: usize = self
            .nursery
            .iter()
            .map(|p| (p.occupied.get() & !p.marks.get()).count_ones() as usize * p.stride)
            .sum();
        self.policy.sample(
            self.nursery_bytes,
            self.nursery_bytes - freed,
            remembered,
            traced,
        )
    }

    // Bulk promotion leaves no old-to-young edge. Post-snapshot objects
    // are protected during marking, and the insertion barrier shades new
    // edges into the old snapshot.
    fn can_promote_all(&self) -> bool {
        self.policy.bulk_remaining > 0
            && self.stats.survivor_bytes == 0
            && self.nursery_bytes <= self.config.threshold.saturating_mul(2)
            && DIRTY.get().is_some()
            && !self.nursery.is_empty()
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
            self.stats.bulk_promotions = self.stats.bulk_promotions.saturating_add(1);
            self.stats.bulk_promoted_bytes = self
                .stats
                .bulk_promoted_bytes
                .saturating_add(self.nursery_bytes);
            self.nursery_bytes = 0;
            self.policy.bulk_remaining -= 1;
            #[cfg(feature = "profile")]
            {
                self.stats.sweep_time += start.elapsed();
            }
        } else {
            self.collect_inner(super::Collection::AutoMinor);
        }
    }
}
