//! Concurrent partial-block drains, reuse after thread exit, excess producers,
//! and an allocation from a TLS destructor registered before the GC lease.
use std::cell::OnceCell;
use std::sync::mpsc;
#[path = "support/barrier.rs"]
mod barrier;
use barrier::Barrier;
use ygc_shared::*;

struct AtExit(OnceCell<mpsc::Sender<()>>);
impl Drop for AtExit {
    fn drop(&mut self) {
        drop(Gc::new(u64::MAX));
        self.0.get().unwrap().send(()).unwrap();
    }
}
thread_local! { static FIRST: AtExit = const { AtExit(OnceCell::new()) }; }

#[test]
fn suspended_publishers_are_fully_visible_and_reusable() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let (threads, waves, records) = if cfg!(miri) {
        (2, 1, 129)
    } else {
        (32, 5, 515)
    };
    let mut total = 0;
    for wave in 0..waves {
        let (tx, rx) = mpsc::channel();
        let barrier = Barrier::new(threads + 1);
        std::thread::scope(|scope| {
            for id in 0..threads {
                let gate = &barrier;
                let tx = tx.clone();
                scope.spawn(move || {
                    FIRST.with(|slot| slot.0.set(tx).unwrap());
                    let root = Gc::new([id as u64, wave as u64]);
                    for i in 0..records - 1 {
                        drop(Gc::new(i as u32));
                    }
                    gate.wait();
                    gate.wait();
                    // Supply more values in precisely the same partial block
                    // that was consumed by the main thread.
                    for i in 0..(id + 3) {
                        drop(Gc::new((i as u16, 42u64)));
                    }
                    assert_eq!(root[0], id as u64);
                    assert_eq!(root[1], wave as u64);
                    gate.wait();
                    gate.wait();
                });
            }
            barrier.wait();
            let snapshot = stats();
            let r = force_collect();
            assert_eq!(snapshot.pending_bytes, r.new_bytes);
            assert_eq!((r.retained, r.examined), (threads, threads * records));
            assert_eq!(stats().pending_bytes, 0);
            total += r.examined;
            barrier.wait();
            barrier.wait();
            let r = collect_young();
            let added = (threads * (threads - 1)) / 2 + 3 * threads;
            assert_eq!((r.reclaimed, r.examined), (added, added));
            total += added;
            barrier.wait();
        });
        // Scope exit alone need not wait for TLS destructors. Count
        // acknowledgements *from* the destructors before the full scan.
        drop(tx);
        assert_eq!(rx.into_iter().count(), threads);
        let r = force_collect();
        assert_eq!((r.new_objects, r.reclaimed), (threads, 2 * threads));
        total += threads;
        let s = stats();
        assert_eq!((s.pending_bytes, s.live), (0, 0));
        assert_eq!((s.allocated, s.reclaimed), (total as u64, total as u64));
        assert_eq!(s.allocated_bytes, s.reclaimed_bytes);
    }
}
