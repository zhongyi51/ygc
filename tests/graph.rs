//! Differential test against a graph of integer indices. The same operations
//! run on the two ownership models, with no heap metadata consulted.
#![cfg(feature = "derive")]
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    Arc,
};
use ygc::{collect_young, force_collect, Gc, GcCell, Leaf, Trace};

struct Count(usize, Arc<[AtomicUsize]>);
impl Drop for Count {
    fn drop(&mut self) {
        self.1[self.0].fetch_add(1, SeqCst);
    }
}

#[derive(Trace)]
struct Vertex {
    id: usize,
    edges: GcCell<[Option<Gc<Vertex>>; 4]>,
    _life: Leaf<Count>,
}

fn live_from(roots: &[Gc<Vertex>], edges: &[[Option<usize>; 4]]) -> Vec<bool> {
    let mut work: Vec<_> = roots.iter().map(|v| v.id).collect();
    let mut live = vec![false; edges.len()];
    while let Some(id) = work.pop() {
        if !std::mem::replace(&mut live[id], true) {
            work.extend(edges[id].iter().flatten().copied());
        }
    }
    live
}

#[test]
fn mutate_promote_and_compare_drop_counts() {
    #[cfg(all(feature = "local-mark", not(feature = "concurrent")))]
    ygc::set_concurrent_marking(true);

    let mut seed = 0x9e3779b9_u32;
    let mut next = |n| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as usize % n
    };
    for case in 0..if cfg!(miri) { 3 } else { 512 } {
        let n = 2 + next(if cfg!(miri) { 5 } else { 192 });
        let hits: Arc<[_]> = (0..n).map(|_| AtomicUsize::new(0)).collect();
        let mut nodes = Vec::new();
        let mut edges = vec![[None; 4]; n];

        for id in 0..n {
            if id == n / 2 {
                collect_young();
            }
            nodes.push(Gc::new(Vertex {
                id,
                edges: GcCell::default(),
                _life: Leaf(Count(id, hits.clone())),
            }));
            let owner = next(nodes.len());
            let slot = next(4);
            nodes[owner].edges.set_edge(slot, Some(&nodes[id]));
            edges[owner][slot] = Some(id);
        }
        #[cfg(not(feature = "concurrent"))]
        ygc::collect_step(1);
        for i in 0..(case % 5 + 1) * n {
            let owner = next(n);
            let slot = next(4);
            let target = (next(5) != 0).then(|| next(n));
            if i % 7 == 0 {
                let mut write = nodes[owner].edges.borrow_mut();
                write[slot] = target.map(|k| nodes[k].clone());
                if i == 0 {
                    // Busy cell: TLS has temporarily rooted its contents.
                    // Shared traversal must leave those references counted.
                    collect_young();
                }
            } else {
                nodes[owner].edges.set_edge(slot, target.map(|k| &nodes[k]));
            }
            edges[owner][slot] = target;
            #[cfg(not(feature = "concurrent"))]
            if i % 101 == 0 {
                ygc::collect_step(1);
            }
        }

        let roots: Vec<_> = nodes.into_iter().filter(|_| next(13) == 0).collect();
        let live = live_from(&roots, &edges);
        force_collect();
        for (id, count) in hits.iter().enumerate() {
            assert_eq!(
                count.load(SeqCst),
                usize::from(!live[id]),
                "case {case}, id {id}"
            );
        }
        for root in &roots {
            let edge = root.edges.borrow();
            for (actual, expected) in edge.iter().zip(edges[root.id]) {
                assert_eq!(actual.as_ref().map(|v| v.id), expected);
            }
        }
        drop(roots);
        force_collect();
        assert!(
            hits.iter().all(|count| count.load(SeqCst) == 1),
            "case {case}"
        );
    }
}
