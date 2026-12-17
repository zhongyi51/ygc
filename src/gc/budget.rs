//! A soft deadline complements the deterministic object budget. Checking
//! every traced object would make sparse page queues disproportionately
//! expensive. Check after the first page, then roughly once per 64 objects.

use std::time::{Duration, Instant};

pub(super) const AUTO_OBJECTS: usize = 1024;

pub(super) struct Budget {
    limit: usize,
    deadline: Option<Instant>,
    poll_at: usize,
    pub(super) expired: bool,
}

impl Budget {
    #[inline]
    pub(super) fn new(limit: usize, target: Option<Duration>) -> Self {
        Self {
            limit,
            deadline: target.and_then(|span| Instant::now().checked_add(span)),
            poll_at: 1,
            expired: false,
        }
    }

    pub(super) fn drain() -> Self {
        Self::new(usize::MAX, None)
    }

    // Make positive progress even when the nursery or the snapshot by
    // itself exhausted the time target.
    #[inline]
    pub(super) fn remaining(&mut self, count: usize) -> bool {
        if count >= self.limit {
            return false;
        }
        if let Some(end) = self.deadline {
            if count >= self.poll_at {
                if Instant::now() >= end {
                    self.expired = true;
                    return false;
                }
                self.poll_at = count.saturating_add(64);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_budget_still_runs_the_first_page() {
        let mut b = Budget::new(100, None);
        b.deadline = Some(Instant::now());
        assert!(b.remaining(0));
        assert!(!b.remaining(1));
        assert!(b.expired);
    }
}
