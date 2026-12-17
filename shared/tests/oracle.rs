#![cfg(feature = "derive")]
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    Arc,
};
use ygc_shared::*;

#[derive(Trace)]
struct Node {
    id: usize,
    edges: GcCell<Vec<Gc<Node>>>,
    count: Leaf<Count>,
}
struct Count(usize, Arc<[AtomicUsize]>);
impl Drop for Count {
    fn drop(&mut self) {
        self.1[self.0].fetch_add(1, SeqCst);
    }
}

fn rand(s: &mut u64, n: usize) -> usize {
    *s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
    ((*s >> 32) as usize) % n
}

#[test]
fn independent_reachability() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let mut seed = 0xa294_1a33_0110;
    for case in 0..if cfg!(miri) { 4 } else { 3000 } {
        let n = 1 + rand(&mut seed, if cfg!(miri) { 7 } else { 96 });
        let count: Arc<[_]> = (0..n).map(|_| AtomicUsize::new(0)).collect();
        let mut nodes = Vec::new();
        for i in 0..n {
            nodes.push(Gc::new(Node {
                id: i,
                edges: GcCell::default(),
                count: Leaf(Count(i, count.clone())),
            }));
            if rand(&mut seed, 9) == 0 {
                collect_young();
            }
        }
        let mut adjacency = vec![Vec::new(); n];
        for (i, s) in nodes.iter().enumerate() {
            for _ in 0..rand(&mut seed, case % 8 + 1) {
                let j = rand(&mut seed, n);
                s.edges.push_ref(&nodes[j]);
                adjacency[i].push(j);
            }
        }
        let roots: Vec<_> = nodes
            .into_iter()
            .filter(|_| rand(&mut seed, 11) == 0)
            .collect();
        let mut work: Vec<_> = roots.iter().map(|x| x.id).collect();
        let mut live = vec![false; n];
        while let Some(i) = work.pop() {
            if !std::mem::replace(&mut live[i], true) {
                work.extend(adjacency[i].iter().copied());
            }
        }
        let p = force_collect();
        assert_eq!(p.examined, n);
        assert_eq!(
            p.retained,
            live.iter().filter(|&&x| x).count(),
            "case {case}"
        );
        for (i, c) in count.iter().enumerate() {
            assert_eq!(c.load(SeqCst), (!live[i]) as usize, "case {case} id {i}");
        }
        for root in &roots {
            assert_eq!(root.count.0 .0, root.id);
            for next in root.edges.borrow().iter() {
                assert!(live[next.id]);
            }
        }
        drop(roots);
        assert_eq!(force_collect().reclaimed, p.retained);
        assert!(count.iter().all(|v| v.load(SeqCst) == 1));
    }
    // No native recursion through Gc edges during trace, marking or drop.
    let n = if cfg!(miri) { 12 } else { 200_000 };
    let count: Arc<[_]> = (0..n).map(|_| AtomicUsize::new(0)).collect();
    let mut chain = None;
    for i in 0..n {
        chain = Some(Gc::new(Node {
            id: i,
            edges: GcCell::new(chain.into_iter().collect()),
            count: Leaf(Count(i, count.clone())),
        }));
    }
    assert_eq!(force_collect().retained, n);
    drop(chain);
    assert_eq!(force_collect().reclaimed, n);
    assert!(count.iter().all(|c| c.load(SeqCst) == 1));
}
