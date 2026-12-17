#![cfg(all(feature = "tokio", feature = "derive", not(miri)))]
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    Arc,
};
use ygc_shared::*;

struct Counter(Arc<AtomicUsize>);
impl Drop for Counter {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}
#[derive(Trace)]
struct Node {
    id: usize,
    check: usize,
    next: GcCell<Option<Gc<Node>>>,
    _drop: Leaf<Counter>,
}
fn node(id: usize, count: &Arc<AtomicUsize>) -> Gc<Node> {
    let n = Gc::new(Node {
        id,
        check: !id,
        next: GcCell::new(None),
        _drop: Leaf(Counter(count.clone())),
    });
    n.next.set_edge(Some(&n));
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn old_slices_interleave_with_allocations_and_full_joins() {
    assert!(configure(Config {
        old_slice_objects: 0,
        ..Config::default()
    })
    .is_err());
    configure(Config {
        schedule: Schedule::Sliced,
        nursery_bytes: 8192,
        batch_objects: 256,
        old_slice_objects: 11,
        min_old_growth: 1,
        pace_bytes: 16384,
        pace_wake_limit: 8,
        history: 256,
    })
    .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let table = Arc::new((0..512).map(|i| node(i, &count)).collect::<Vec<_>>());
    let mut jobs = Vec::new();
    for t in 0..16 {
        let (count, table) = (count.clone(), table.clone());
        jobs.push(tokio::spawn(budgeted(async move {
            for i in 0..4096 {
                let pos = (i * 31 + t * 11) % 512;
                let g = node(512 + i * 16 + t, &count);
                if i % 7 == 0 {
                    g.next.set_edge(Some(&table[(pos + 3) % 512]));
                }
                let previous = table[pos].next.replace(Some(g)).unwrap();
                let r = &*previous;
                if i % 32 == 0 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(r.id, !r.check);
                if i % 3 == 0 {
                    table[(pos + 17) % 512].next.replace(Some(previous));
                }
                if i % 1024 == 1023 && t % 4 == 0 {
                    collect_async().await;
                }
            }
        })));
    }
    for job in jobs {
        job.await.unwrap();
    }
    for n in &*table {
        assert_eq!(n.id, !n.check);
    }
    drop(table);
    collect_async().await;
    let s = stats();
    assert!(s.old_only >= 1 && s.slices > 4 * s.old_only);
    assert!(history()
        .iter()
        .all(|r| r.slices == 0 || (r.full && r.old_only && r.total >= r.max_slice)));
    assert_eq!(
        (s.live, s.pending_bytes, s.drop_panics, s.quarantined),
        (0, 0, 0, 0)
    );
    assert_eq!(s.allocated, s.reclaimed);
    assert_eq!(count.load(SeqCst), 512 + 16 * 4096);
}
