//! Reusable rendezvous for native test threads. A participant cannot lap
//! the current generation because every round needs all participants.
use parking_lot::Mutex;

pub struct Barrier {
    parties: usize,
    state: Mutex<(usize, bool)>,
    #[cfg(not(miri))]
    changed: parking_lot::Condvar,
}

impl Barrier {
    pub fn new(parties: usize) -> Self {
        assert_ne!(parties, 0);
        Self {
            parties,
            state: Mutex::new((0, false)),
            #[cfg(not(miri))]
            changed: parking_lot::Condvar::new(),
        }
    }

    // Only the test rendezvous yields under Miri. parking_lot_core's
    // thread parking queue cannot run under Tree Borrows. Library locks
    // (including GcCell and the collector) always use the real backend.
    #[cfg(miri)]
    pub fn wait(&self) {
        let lock = || loop {
            if let Some(g) = self.state.try_lock() {
                break g;
            }
            std::thread::yield_now();
        };
        let mut state = lock();
        let round = state.1;
        state.0 += 1;
        if state.0 == self.parties {
            *state = (0, !round);
            return;
        }
        drop(state);
        while lock().1 == round {
            std::thread::yield_now();
        }
    }

    #[cfg(not(miri))]
    pub fn wait(&self) {
        let mut state = self.state.lock();
        let round = state.1;
        state.0 += 1;
        if state.0 == self.parties {
            *state = (0, !round);
            self.changed.notify_all();
        } else {
            self.changed.wait_while(&mut state, |s| s.1 == round);
        }
    }
}
