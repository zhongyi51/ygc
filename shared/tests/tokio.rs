#![cfg(all(feature = "tokio", feature = "derive", not(miri)))]
use std::future::{poll_fn, Future};
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    Arc,
};
use std::task::Poll;
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::sync::{mpsc, oneshot};
use ygc_shared::*;

#[derive(Trace)]
struct Node {
    id: u64,
    edge: GcCell<Option<Gc<Node>>>,
    _drop: Leaf<Counter>,
}
struct Counter(Arc<AtomicUsize>);
impl Drop for Counter {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

fn node(id: u64, count: &Arc<AtomicUsize>) -> Gc<Node> {
    let n = Gc::new(Node {
        id,
        edge: GcCell::new(None),
        _drop: Leaf(Counter(count.clone())),
    });
    n.edge.set_edge(Some(&n));
    n
}

fn runtime() -> tokio::runtime::Runtime {
    Builder::new_current_thread().enable_time().build().unwrap()
}

#[test]
fn migration_cancellation_backpressure_and_stalled_destructor() {
    configure(Config {
        schedule: Schedule::Background,
        nursery_bytes: 4096,
        pace_bytes: 1,
        history: 128,
        ..Config::default()
    })
    .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    // A nonallocating future should not pay for a neighbor's pressure.
    runtime().block_on(async {
        drop(Gc::new(43u64));
        budgeted(async { tokio::task::yield_now().await }).await;
        assert_eq!(stats().paced, 0);
        let x = budgeted(async {
            let n = Gc::new(44u64);
            let borrow = &*n;
            tokio::task::yield_now().await;
            *borrow
        })
        .await;
        assert_eq!(x, 44);
        assert_eq!(stats().paced, 1);
        collect_async().await;
        assert_eq!(stats().live, 0);
    });

    // Poll a future to Pending on one runtime, then move its pinned Box
    // by channel to another OS thread. A borrow is live across the yield.
    let n = node(123, &count);
    let (tx, rx) = std::sync::mpsc::channel();
    let first = std::thread::spawn(move || {
        let here = std::thread::current().id();
        let mut future = Box::pin(async move {
            let borrowed: &Node = &n;
            tokio::task::yield_now().await;
            assert_ne!(std::thread::current().id(), here);
            assert_eq!(borrowed.id, 123);
            assert!(Gc::ptr_eq(borrowed.edge.borrow().as_ref().unwrap(), &n));
        });
        runtime().block_on(poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        }));
        tx.send(future).unwrap();
    });
    first.join().unwrap();
    let second = runtime();
    second.block_on(async {
        collect_async().await;
        assert_eq!(count.load(SeqCst), 0);
        rx.recv().unwrap().await;
        collect_async().await;
        assert_eq!(count.load(SeqCst), 1);

        let cancelled = node(124, &count);
        let (ready_tx, ready_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = ready_tx.send(());
            std::future::pending::<()>().await;
            drop(cancelled);
        });
        ready_rx.await.unwrap();
        collect_async().await;
        assert_eq!(count.load(SeqCst), 1);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        collect_async().await;
        assert_eq!(count.load(SeqCst), 2);

        drop(node(125, &count));
        assert!(pace().await);
        collect_async().await;
        assert_eq!(count.load(SeqCst), 3);

        // Intentionally stall one ordinary destructor on the GC worker.
        // A current-thread executor must still run its timer and be able
        // to allocate, cancel a waiter and subsequently collect again.
        struct Slow(
            Option<oneshot::Sender<()>>,
            std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        );
        impl Drop for Slow {
            fn drop(&mut self) {
                self.0.take().unwrap().send(()).unwrap();
                self.1
                    .get_mut()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
        }
        let (ready, start) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        drop(Gc::new(Leaf(Slow(
            Some(ready),
            std::sync::Mutex::new(wait),
        ))));
        let canceled = tokio::spawn(collect_async());
        start.await.unwrap();
        canceled.abort();
        assert!(canceled.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_millis(2)).await;
        let root = node(126, &count);
        release.send(()).unwrap();
        collect_async().await;
        assert_eq!(root.id, 126);
        drop(root);
        collect_async().await;
        assert_eq!(count.load(SeqCst), 4);
        assert_eq!(stats().drop_panics, 0);
    });

    let rt = Builder::new_multi_thread()
        .worker_threads(4)
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let (tx, mut rx) = mpsc::channel::<Gc<Node>>(17);
        let mut handles = Vec::new();
        for i in 0..32 {
            let (tx, count) = (tx.clone(), count.clone());
            handles.push(tokio::spawn(async move {
                for j in 0..512 {
                    let node = node(i * 512 + j, &count);
                    let borrowed = &*node;
                    tokio::task::yield_now().await;
                    assert_eq!(borrowed.id, i * 512 + j);
                    tx.send(node).await.unwrap();
                    if j % 127 == 0 {
                        collect_async().await;
                    }
                }
            }));
        }
        drop(tx);
        let mut seen = vec![false; 32 * 512];
        while let Some(next) = rx.recv().await {
            let edge = { next.edge.borrow().clone().unwrap() };
            tokio::task::yield_now().await;
            assert!(Gc::ptr_eq(&next, &edge));
            assert!(!std::mem::replace(&mut seen[edge.id as usize], true));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert!(seen.into_iter().all(|x| x));
        collect_async().await;
    });
    assert_eq!(count.load(SeqCst), 4 + 32 * 512);
    assert_eq!(stats().live, 0);
    assert_eq!(stats().drop_panics, 0);
}
