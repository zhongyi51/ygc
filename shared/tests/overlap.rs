#![cfg(all(feature = "derive", feature = "tokio", not(miri)))]
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    mpsc, Arc, Mutex,
};
use std::time::Duration;
use ygc_shared::*;

struct Pause(Option<mpsc::Sender<String>>, Mutex<mpsc::Receiver<()>>);
impl Drop for Pause {
    fn drop(&mut self) {
        self.0
            .take()
            .unwrap()
            .send(
                std::thread::current()
                    .name()
                    .unwrap_or_default()
                    .to_string(),
            )
            .unwrap();
        self.1
            .get_mut()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
    }
}

#[derive(Trace)]
struct Item {
    value: usize,
    check: usize,
    link: GcCell<Option<Gc<Item>>>,
    _count: Leaf<Count>,
}
struct Count(Arc<AtomicUsize>);
impl Drop for Count {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

fn item(value: usize, drops: &Arc<AtomicUsize>) -> Gc<Item> {
    let x = Gc::new(Item {
        value,
        check: !value,
        link: GcCell::new(None),
        _count: Leaf(Count(drops.clone())),
    });
    x.link.set_edge(Some(&x));
    x
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn old_sweep_stalls_while_young_cycles_and_mutation_continue() {
    configure(Config {
        schedule: Schedule::Overlap,
        min_old_growth: 1,
        nursery_bytes: 16384,
        batch_objects: 512,
        pace_bytes: 1,
        ..Config::default()
    })
    .unwrap();
    let (tx, entered) = mpsc::channel();
    let (go, rx) = mpsc::channel();
    let slow = Gc::new(Leaf(Pause(Some(tx), Mutex::new(rx))));
    let count = Arc::new(AtomicUsize::new(0));
    let old = item(999, &count);
    assert_eq!(collect_young().retained, 2);
    drop(slow);

    // The new cycle and old object refer to one another across cohorts.
    let new = item(1000, &count);
    old.link.set_edge(Some(&new));
    new.link.set_edge(Some(&old));
    drop(new);
    assert!(pace().await);
    assert_eq!(
        entered.recv_timeout(Duration::from_secs(5)).unwrap(),
        "ygc-old"
    );
    let initial = stats().cycles;
    for i in 0..10 {
        drop(item(i, &count));
        assert!(pace().await);
    }
    assert_eq!(stats().cycles, initial + 10);
    assert_eq!(count.load(SeqCst), 10);
    assert_eq!(old.link.borrow().as_ref().unwrap().value, 1000);
    go.send(()).unwrap();
    drop(old);
    collect_async().await;
    assert_eq!(count.load(SeqCst), 12);
    assert!(stats().old_only >= 1);
    assert_eq!(stats().live, 0);

    // Mutations and moves through old and young pages, occasional explicit
    // full joins, cancellation-safe pacing and independent old reclamation.
    const THREADS: usize = 6;
    const OPS: usize = 20000;
    const N: usize = 128;
    let table: Arc<Vec<_>> = Arc::new((0..N).map(|i| item(i, &count)).collect());
    let mut jobs = Vec::new();
    for id in 0..THREADS {
        let (table, count) = (table.clone(), count.clone());
        jobs.push(tokio::spawn(async move {
            for i in 0..OPS {
                let a = &table[(i * 167 + id * 5) % N];
                let b = &table[(i * 31 + id) % N];
                let child = item(i + id * OPS, &count);
                if i % 3 == 0 {
                    child.link.set_edge(Some(b));
                }
                let prior = a.link.replace(Some(child)).unwrap();
                let value = &*prior;
                if i % 128 == 0 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(value.value, !value.check);
                if i % 5 == 0 {
                    b.link.replace(Some(prior));
                }
                if i % 4093 == 0 {
                    collect_async().await;
                } else if i % 512 == 0 {
                    pace().await;
                }
            }
        }));
    }
    for job in jobs {
        job.await.unwrap();
    }
    drop(table);
    collect_async().await;
    let s = stats();
    assert_eq!(s.live, 0);
    assert_eq!(s.allocated, s.reclaimed);
    assert_eq!(s.drop_panics, 0);
    assert!(s.old_only > 1);
    assert_eq!(count.load(SeqCst), 12 + N + OPS * THREADS);
}
