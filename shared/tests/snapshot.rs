//! Finite-state check of the snapshot argument (not a memory model or
//! a proof of the unsafe code). Two vertices, two outside slots, arbitrary
//! candidate and skipped-cell masks, two ordered mutations in five windows.
//! The semantic oracle follows the actual graph, not the recorded one.
#![cfg(not(miri))]

const EMPTY: u8 = 2;
fn bit(v: u8) -> u8 {
    (1u8 << v) & 3
}

#[derive(Clone, Copy, Debug)]
struct Model {
    // slots 0 and 1 belong to the like-numbered vertex.
    slots: [u8; 4],
    sample: [u8; 2],
    captured: [u8; 2],
    sampled: u8,
    watched: u8,
    dirty: u8,
    added: u8,
    cohort: u8,
    busy: u8,
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Move(usize, usize),
    Copy(usize, usize),
    Delete(usize),
    Swap(usize, usize),
}

impl Model {
    fn visible(&self) -> u8 {
        // Even an unreachable object outside this pass might later need
        // to decrement its handles. Its edges count as outside roots.
        let mut live = (3 ^ self.cohort) | bit(self.slots[2]) | bit(self.slots[3]);
        for _ in 0..2 {
            for v in 0..2 {
                if live & (1 << v) != 0 {
                    live |= bit(self.slots[v]);
                }
            }
        }
        live
    }
    fn event(&mut self, event: usize) {
        let v = event % 2;
        let mask = (1 << v) & self.cohort;
        if event < 2 {
            self.sample[v] = self.slots.iter().filter(|&&slot| slot == v as u8).count() as u8;
            self.sampled |= mask;
        } else if event < 4 && self.busy & mask == 0 && mask != 0 {
            self.captured[v] = self.slots[v];
            self.watched |= mask;
        }
    }
    fn apply(&mut self, action: Action) -> bool {
        use Action::*;
        let (a, b) = match action {
            Move(a, b) | Copy(a, b) | Swap(a, b) => (a, b),
            Delete(a) => (a, a),
        };
        let accessed = (1 << a) | (1 << b);
        if accessed & 3 & !self.visible() != 0 {
            return false;
        }
        let src = self.slots[a];
        if src == EMPTY && !matches!(action, Swap(..)) {
            return false;
        }
        self.dirty |= self.watched & (1 << b);
        match action {
            Move(..) => {
                self.dirty |= self.watched & (1 << a);
                self.slots[b] = src;
                self.slots[a] = EMPTY;
            }
            Copy(..) => {
                self.added |= self.sampled & bit(src);
                self.slots[b] = src;
            }
            Delete(..) => self.slots[a] = EMPTY,
            Swap(..) => {
                self.dirty |= self.watched & (1 << a);
                self.slots.swap(a, b);
            }
        }
        true
    }

    fn retained(&self, track_clones: bool, track_moves: bool) -> u8 {
        let mut roots = if track_clones { self.added } else { 0 };
        for v in 0..2 {
            if self.cohort & (1 << v) == 0 {
                continue;
            }
            let incoming = self.captured.iter().filter(|&&s| s == v as u8).count() as u8;
            if self.sample[v] > incoming {
                roots |= 1 << v;
            }
            if track_moves && self.dirty & (1 << v) != 0 {
                roots |= bit(self.captured[v]);
            }
        }
        let mut keep = roots;
        for _ in 0..2 {
            for v in 0..2 {
                if keep & (1 << v) != 0 {
                    keep |= bit(self.captured[v]);
                }
            }
        }
        keep & self.cohort
    }
}

#[test]
fn two_mutations_around_per_object_samples_edge_scans_and_the_cut() {
    use Action::*;
    let mut actions = Vec::new();
    for a in 0..4 {
        actions.push(Delete(a));
        for b in 0..4 {
            if a != b {
                actions.extend([Move(a, b), Copy(a, b)]);
            }
            if a < b {
                actions.push(Swap(a, b));
            }
        }
    }
    let (mut cases, mut loses_clone, mut loses_move) = (0u64, 0u64, 0u64);
    for cohort in 1..4 {
        for busy in 0..4 {
            if busy & cohort != busy {
                continue;
            }
            for code in 0..81u8 {
                let slots = [code % 3, (code / 3) % 3, (code / 9) % 3, code / 27];
                let mut state = Model {
                    slots,
                    sample: [0; 2],
                    captured: [EMPTY; 2],
                    cohort,
                    busy,
                    added: 0,
                    watched: 0,
                    sampled: 0,
                    dirty: 0,
                };
                for first in 0..5 {
                    state.event(first);
                    for &a in &actions {
                        let mut once = state;
                        if first == 4 {
                            once.watched = 0;
                        }
                        if !once.apply(a) {
                            continue;
                        }
                        for second in first..5 {
                            if second != first {
                                once.event(second);
                            }
                            if second == 4 {
                                once.watched = 0;
                            }
                            for &b in &actions {
                                let mut last = once;
                                if !last.apply(b) {
                                    continue;
                                }
                                for later in second + 1..4 {
                                    last.event(later);
                                }
                                let needed = last.visible() & cohort;
                                let keep = last.retained(true, true);
                                assert_eq!(
                                    needed & !keep,
                                    0,
                                    "{last:?} after {a:?} @ {first}, {b:?} @ {second}"
                                );
                                cases += 1;
                                loses_clone += u64::from(needed & !last.retained(false, true) != 0);
                                loses_move += u64::from(needed & !last.retained(true, false) != 0);
                            }
                        }
                    }
                }
            }
        }
    }
    // The checker must reject both deliberately broken variants.
    assert!(cases > 100_000 && loses_clone > 0 && loses_move > 0);
    eprintln!(
        "valid schedules {cases}, missing clone barrier {loses_clone}, missing watch {loses_move}"
    );
}
