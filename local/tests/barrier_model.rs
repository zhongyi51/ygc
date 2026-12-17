//! Enumerate small old graphs and transfer an edge to an already scanned
//! page. A missed insertion barrier can lose a vertex even with a perfect
//! generational remembered set. A missed invalidation can lose it next round.
#![cfg(feature = "unstable-stats")]

use std::cell::Cell;
use ygc::{collect_step, collect_young, force_collect, metrics, Finalize, Gc, GcCell, Trace};

thread_local! {
    static DEAD: Cell<u8> = const { Cell::new(0) };
}

#[derive(Trace)]
struct Vertex {
    id: u8,
    next: GcCell<Option<Gc<Vertex>>>,
}

impl Vertex {
    fn new(id: u8) -> Gc<Self> {
        Gc::new(Self {
            id,
            next: GcCell::default(),
        })
    }
}

impl Finalize for Vertex {
    fn finalize(&self) {
        let bit = 1 << self.id;
        assert_eq!(DEAD.get() & bit, 0, "finalized twice");
        DEAD.set(DEAD.get() | bit);
    }
}

// Vertices 0, 1, 2 each have one optional outgoing edge. Code 3 is null.
// The separate young vertex 3 has a self-loop and no edges into this graph.
fn closure(mut live: u8, edges: [u8; 3]) -> u8 {
    loop {
        let prev = live;
        for (i, j) in edges.iter().copied().enumerate() {
            if prev & (1 << i) != 0 && j < 3 {
                live |= 1 << j;
            }
        }
        if live == prev {
            return live;
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Local,
    #[cfg(feature = "concurrent")]
    Capture,
    #[cfg(feature = "concurrent")]
    Submit,
}

fn exercise(phase: Phase, graph: u8, mask: u8, source: usize, targeted: bool) {
    DEAD.set(0);
    // Allocate in this order so the first page contains only the two sinks.
    let sink = Gc::new(GcCell::new(None::<Gc<Vertex>>));
    let side = Gc::new(GcCell::new(None::<Gc<Vertex>>));
    let mut edges: [u8; 3] = std::array::from_fn(|i| (graph >> (2 * i)) & 3);
    let mut roots = [0, 1, 2].map(|id| Some(Vertex::new(id)));
    for (v, j) in roots.iter().zip(edges) {
        v.as_ref()
            .unwrap()
            .next
            .set_edge(roots.get(j as usize).and_then(Option::as_ref));
    }
    collect_young();
    for (i, slot) in roots.iter_mut().enumerate() {
        if mask & (1 << i) == 0 {
            *slot = None;
        }
    }
    match phase {
        #[cfg(feature = "concurrent")]
        Phase::Submit => {
            // Worker progress is deliberately unconstrained. Busy jobs can
            // also cause a synchronous replay and finish this cycle early.
            collect_step(usize::MAX);
        }
        _ => {
            let before = metrics().traced_objects;
            assert!(!collect_step(1));
            assert_eq!(metrics().traced_objects - before, 2);
        }
    }
    let from = &roots[source].as_ref().unwrap().next;
    if targeted {
        sink.set_edge(from.borrow().as_ref());
    } else {
        *sink.borrow_mut() = from.borrow().clone();
    }
    from.set_edge(None);
    drop(roots);
    let moved = std::mem::replace(&mut edges[source], 3);
    let required = closure((1 << moved) & 7, edges) | 8;

    let young = Vertex::new(3);
    young.next.set_edge(Some(&young));
    side.set_edge(Some(&young));
    drop(young);
    let guard = sink.borrow();
    let borrowed = guard.as_deref();
    collect_young();
    for _ in 0..2 {
        assert!((0..256).any(|_| collect_step(1)));
        let alive = 15 & !DEAD.get();
        let context = (phase, graph, mask, source, targeted);
        assert_eq!(alive & required, required, "lost a root path {context:?}");
        assert_eq!(closure(alive, edges), alive, "dangling edge {context:?}");
        assert_eq!(borrowed.map(|v| v.id).unwrap_or(3), moved);
        assert_eq!(side.borrow().as_ref().unwrap().id, 3);
    }
    force_collect();
    assert_eq!(DEAD.get(), 15 ^ required);
    drop(guard);
    drop((sink, side));
    force_collect();
    assert_eq!(DEAD.get(), 15);
    assert_eq!(metrics().reserved_bytes, 0);
}

fn enumerate(phase: Phase) {
    #[cfg(feature = "concurrent")]
    ygc::set_concurrent_marking(!matches!(phase, Phase::Local));
    let mut count = 0;
    for graph in 0..64 {
        for mask in 1..8 {
            for source in 0..3 {
                if mask & (1 << source) == 0 {
                    continue;
                }
                if cfg!(miri) && !matches!((graph, mask, source), (9, 1, 0) | (33, 4, 2)) {
                    continue;
                }
                for targeted in [false, true] {
                    exercise(phase, graph, mask, source, targeted);
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, if cfg!(miri) { 4 } else { 1536 });
    #[cfg(feature = "concurrent")]
    assert_eq!(
        metrics().concurrent_jobs > 0,
        !matches!(phase, Phase::Local)
    );
}

#[test]
fn old_edge_transfer_and_young_self_loop_on_independent_heaps() {
    std::thread::scope(|s| {
        s.spawn(|| enumerate(Phase::Local));
        #[cfg(feature = "concurrent")]
        {
            s.spawn(|| enumerate(Phase::Capture));
            s.spawn(|| enumerate(Phase::Submit));
        }
    });
}
