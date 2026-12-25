//! A waking executor may drop a waiter or panic. GC notifications must not
//! hold collection locks, and a full request made mid-cycle needs a new pass.
#![cfg(all(feature = "tokio", not(miri)))]

use parking_lot::Mutex;
use std::future::Future;
use std::sync::{mpsc, Arc};
use std::task::{Context, Wake, Waker};
use std::time::Duration;
use ygc_shared::*;

const LIMIT: Duration = Duration::from_secs(10);

struct Hold(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);
impl Drop for Hold {
    fn drop(&mut self) {
        self.0.send(()).unwrap();
        self.1.get_mut().recv_timeout(LIMIT).unwrap();
    }
}

struct FailingWake(mpsc::Sender<()>);
impl Wake for FailingWake {
    fn wake(self: Arc<Self>) {
        // No locks needed by the heap may be held by the caller.
        assert_eq!(stats().reclaimed, 1);
        self.0.send(()).unwrap();
        panic!("one intentional panic in a user waker");
    }
}

#[tokio::test]
async fn coalesced_full_requests_survive_cancellation_and_a_failing_waker() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let (held, entered) = mpsc::channel();
    let (go, release) = mpsc::channel();
    let (woke, notified) = mpsc::channel();
    drop(Gc::new(Leaf(Hold(held, Mutex::new(release)))));
    let mut first = Box::pin(collect_async());
    let fail = Waker::from(Arc::new(FailingWake(woke)));
    assert!(first
        .as_mut()
        .poll(&mut Context::from_waker(&fail))
        .is_pending());
    entered.recv_timeout(LIMIT).unwrap();

    // This allocation was not in the first snapshot. Queue both live and
    // immediately cancelled waiters before the first collection finishes.
    drop(Gc::new(44u32));
    let mut waiters = Vec::new();
    for i in 0..64 {
        let mut next = Box::pin(collect_async());
        assert!(next
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending());
        if i % 2 == 0 {
            waiters.push(next);
        }
    }
    go.send(()).unwrap();
    notified.recv_timeout(LIMIT).unwrap();
    drop(first);
    tokio::time::timeout(LIMIT, async {
        for future in waiters {
            let report = future.await;
            assert_eq!((report.sequence, report.reclaimed), (2, 1));
            assert!(report.full && report.explicit);
        }
        drop(Gc::new(55u32));
        let report = collect_async().await;
        assert_eq!((report.sequence, report.reclaimed), (3, 1));
    })
    .await
    .unwrap();
    let s = stats();
    assert_eq!(
        (s.drop_panics, s.allocated, s.reclaimed, s.live),
        (0, 3, 3, 0)
    );
}
