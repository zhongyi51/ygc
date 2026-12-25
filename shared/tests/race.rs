#![cfg(feature = "derive")]
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    Arc,
};
#[path = "support/barrier.rs"]
mod barrier;
use barrier::Barrier;
use ygc_shared::*;

const CHECK: u64 = 0x4599_67bb_d439_9912;
struct Count(Arc<AtomicUsize>);
impl Drop for Count {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[derive(Trace)]
struct Node {
    id: u64,
    check: u64,
    edges: GcCell<Vec<Gc<Node>>>,
    _count: Leaf<Count>,
}
fn node(id: u64, count: &Arc<AtomicUsize>) -> Gc<Node> {
    Gc::new(Node {
        id,
        check: id ^ CHECK,
        edges: GcCell::default(),
        _count: Leaf(Count(count.clone())),
    })
}
fn step(s: &mut u64) -> usize {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s as usize
}
fn check(n: &Node) {
    assert_eq!(n.id ^ CHECK, n.check);
}

#[test]
fn parallel_mutation_moves_and_clones() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let (n, times, workers) = if cfg!(miri) {
        (4, 4, 2)
    } else {
        (511, 25_000, 6)
    };
    let count = Arc::new(AtomicUsize::new(0));
    let table: Vec<_> = (0..n).map(|i| node(i as u64, &count)).collect();
    for (i, entry) in table.iter().enumerate() {
        entry.edges.push_ref(&table[(i + 1) % n]);
        entry.edges.push_ref(entry);
    }
    let start = Barrier::new(workers + 1);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let gc = scope.spawn(|| {
            start.wait();
            let mut rounds = 0;
            while !done.load(SeqCst) || rounds < 2 {
                if rounds % 7 == 0 {
                    force_collect();
                } else {
                    collect_young();
                }
                rounds += 1;
                std::thread::yield_now();
            }
            rounds
        });
        let mut tasks = Vec::new();
        for t in 0..workers {
            let (count, table, start) = (&count, &table, &start);
            tasks.push(scope.spawn(move || {
                let mut seed = (t + 1) as u64;
                start.wait();
                let mut private = table[t].clone();
                for i in 0..times {
                    let a = &table[step(&mut seed) % n];
                    let b = &table[step(&mut seed) % n];
                    let new = node((n + t * times + i) as u64, count);
                    new.edges.push_ref(&new);
                    new.edges.push_ref(b);
                    // Move one count rather than cloning it. No two
                    // different locks are held by the same writer.
                    let value = a.edges.replace_at(0, new);
                    check(&value);
                    private = b.edges.replace_at(1, private);
                    check(&private);
                    let other = { value.edges.borrow()[0].clone() };
                    check(&other);
                    if i % 13 == 0 {
                        a.edges.swap_indices(0, 1);
                    }
                    if i % 43 == 0 {
                        std::thread::yield_now();
                    }
                }
            }));
        }
        for task in tasks {
            task.join().unwrap();
        }
        done.store(true, SeqCst);
        assert!(gc.join().unwrap() >= 2);
    });
    for root in &table {
        check(root);
        for edge in &*root.edges.borrow() {
            check(edge);
        }
    }
    drop(table);
    force_collect();
    assert_eq!(count.load(SeqCst), n + workers * times);
    assert_eq!(stats().live, 0);
}
