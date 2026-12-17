#![cfg(feature = "concurrent")]
use ygc::{force_collect, Gc, GcCell};

#[test]
fn heap_outlives_allocating_thread() {
    fn share<T: Send + Sync + 'static>() {}
    share::<Gc<GcCell<Vec<Gc<String>>>>>();
    let graph =
        std::thread::spawn(|| Gc::new(GcCell::new(vec![Gc::new(String::from("from worker"))])))
            .join()
            .unwrap();
    force_collect();
    std::thread::scope(|scope| {
        scope.spawn(|| graph.push(Gc::new("second".to_owned())));
        scope.spawn(force_collect);
    });
    assert_eq!(&**graph.borrow()[0], "from worker");
    assert_eq!(&**graph.borrow()[1], "second");
    drop(graph);
    force_collect();
}

#[cfg(all(feature = "tokio", not(miri)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_frame_and_channel_hold_implicit_roots() {
    use tokio::{sync::mpsc, task};
    use ygc::{budgeted, collect_async, pace};
    let (tx, mut rx) = mpsc::channel(1);
    let producer = tokio::spawn(budgeted(async move {
        for n in 0..64 {
            let root = Gc::new(GcCell::new(vec![Gc::new(n)]));
            tx.send(root).await.unwrap();
            pace().await;
        }
    }));
    let consumer = tokio::spawn(async move {
        let mut n = 0;
        while let Some(root) = rx.recv().await {
            // Keep only a borrow of a handle across await, no synchronous guard.
            let handle: &GcCell<_> = &root;
            task::yield_now().await;
            if n % 8 == 0 {
                collect_async().await;
            }
            assert_eq!(*handle.borrow()[0], n);
            n += 1;
        }
        n
    });
    producer.await.unwrap();
    assert_eq!(consumer.await.unwrap(), 64);
    collect_async().await;
}
