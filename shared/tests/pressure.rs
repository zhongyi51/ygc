//! A large herd waiting for progress should not be broadcast on every pass.
#![cfg(all(feature = "tokio", not(miri)))]

use parking_lot::Mutex;
use std::future::Future;
use std::sync::{mpsc, Arc};
use std::task::{Context, Wake, Waker};
use std::time::Duration;
use ygc_shared::*;

const TIMEOUT: Duration = Duration::from_secs(10);
struct Stop(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.send(()).unwrap();
        self.1.get_mut().recv_timeout(TIMEOUT).unwrap();
    }
}
fn pause_next() -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (start, ready) = mpsc::channel();
    let (go, release) = mpsc::channel();
    drop(Gc::new(Leaf(Stop(start, Mutex::new(release)))));
    (ready, go)
}

struct Record(usize, mpsc::Sender<usize>);
impl Wake for Record {
    fn wake(self: Arc<Self>) {
        // Reenter a public read-only API during notification.
        assert!(stats().cycles > 0);
        self.1.send(self.0).unwrap();
    }
}

#[tokio::test]
async fn pressure_wakes_fifo_without_delaying_full_requests() {
    assert!(configure(Config {
        pace_wake_limit: 0,
        ..Config::default()
    })
    .is_err());
    configure(Config {
        schedule: Schedule::Background,
        batch_objects: 32,
        nursery_bytes: 1 << 18,
        pace_bytes: 1024,
        pace_wake_limit: 4,
        ..Config::default()
    })
    .unwrap();
    let (first_started, release_first) = pause_next();
    let mut full = Box::pin(collect_async());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(full.as_mut().poll(&mut cx).is_pending());
    first_started.recv_timeout(TIMEOUT).unwrap();
    // All of these allocations are now outside the first snapshot.
    for i in 0..4096 {
        drop(Gc::new(i as u64));
    }
    // The last slot of the single shard is processed in the next batch.
    let (second_started, release_second) = pause_next();
    let (notify, received) = mpsc::channel();
    let mut waiters = Vec::new();
    for i in 0..128 {
        let mut future = Box::pin(ygc_shared::pace());
        let waker = Waker::from(Arc::new(Record(i, notify.clone())));
        assert!(future
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        if i % 3 != 2 {
            waiters.push(future);
        }
    }
    release_first.send(()).unwrap();
    second_started.recv_timeout(TIMEOUT).unwrap();
    // The full request is complete, but progress was sent only to the
    // first waiter. Everyone else waits on the FIFO, with no re-poll.
    assert_eq!(full.await.reclaimed, 1);
    assert_eq!(received.try_iter().collect::<Vec<_>>(), [0]);
    assert!(stats().pending_bytes > 2048);
    let mut join = Box::pin(collect_async());
    assert!(join.as_mut().poll(&mut cx).is_pending());
    release_second.send(()).unwrap();
    tokio::time::timeout(TIMEOUT, async {
        let report = join.await;
        assert_eq!(report.sequence, 3);
        assert!(report.full);
        for future in waiters {
            assert!(future.await);
        }
    })
    .await
    .unwrap();
    let s = stats();
    assert_eq!(
        (s.allocated, s.reclaimed, s.live, s.drop_panics),
        (4098, 4098, 0, 0)
    );
    assert_eq!(s.paced, 128);

    // Repeat at ordinary pressure (between the low and high thresholds).
    // No explicit collection this time to take care of remaining waiters.
    let (entered, resume) = pause_next();
    let mut start = Box::pin(collect_async());
    assert!(start.as_mut().poll(&mut cx).is_pending());
    entered.recv_timeout(TIMEOUT).unwrap();
    while stats().pending_bytes < 1200 {
        drop(Gc::new(1u64));
    }
    let (busy, finish) = pause_next();
    assert!(stats().pending_bytes < 2048);
    let (notify, received) = mpsc::channel();
    let mut waiters = Vec::new();
    for i in 0..17 {
        let mut future = Box::pin(ygc_shared::pace());
        let waker = Waker::from(Arc::new(Record(i, notify.clone())));
        assert!(future
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        waiters.push(future);
    }
    resume.send(()).unwrap();
    busy.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(start.await.reclaimed, 1);
    assert_eq!(received.try_iter().collect::<Vec<_>>(), [0, 1, 2, 3]);
    finish.send(()).unwrap();
    tokio::time::timeout(TIMEOUT, async {
        for future in waiters {
            assert!(future.await);
        }
    })
    .await
    .unwrap();
    collect_async().await;
    let s = stats();
    assert_eq!(s.allocated, s.reclaimed);
    assert_eq!((s.live, s.drop_panics, s.paced), (0, 0, 145));

    // A progress waiter may be drained by a full pass which has already
    // taken its snapshot. A later threshold crossing must still schedule
    // new work, even if that waiter is cancelled and no more tasks run.
    let (entered, resume) = pause_next();
    let mut full = Box::pin(collect_async());
    assert!(full.as_mut().poll(&mut cx).is_pending());
    entered.recv_timeout(TIMEOUT).unwrap();
    drop(Gc::new([0u8; 1024]));
    let mut progress = Box::pin(pace());
    assert!(progress.as_mut().poll(&mut cx).is_pending());
    drop(progress);
    let (next, finish) = pause_next();
    for _ in 0..16 {
        drop(Gc::new([0u8; 16384]));
    }
    resume.send(()).unwrap();
    assert_eq!(full.await.reclaimed, 1);
    next.recv_timeout(TIMEOUT).expect("automatic request lost");
    finish.send(()).unwrap();
    collect_async().await;
    assert_eq!(stats().live, 0);
}
