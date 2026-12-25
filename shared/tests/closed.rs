//! Closed cycles, outgoing edges and ordinary Rust cleanup in the same process.
#![cfg(feature = "derive")]

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use ygc_shared::*;

#[derive(Trace)]
struct Frame {
    id: usize,
    next: GcCell<Option<Gc<Frame>>>,
}

fn frame(id: usize) -> Gc<Frame> {
    Gc::new(Frame {
        id,
        next: GcCell::new(None),
    })
}

fn pair(i: usize) -> Gc<Frame> {
    let a = frame(i);
    let b = frame(i + 1);
    b.next.set_edge(Some(&a));
    a.next.replace(Some(b));
    a
}

#[derive(Trace)]
struct Resource {
    owner: Gc<Frame>,
    _io: Leaf<Counter>,
}

static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Counter;

impl Drop for Counter {
    fn drop(&mut self) {
        DROPS.fetch_add(1, SeqCst);
    }
}

#[test]
fn dead_subgraphs_may_own_ordinary_resources_or_edges_to_the_live_heap() {
    configure(Config {
        schedule: Schedule::Manual,
        batch_objects: 129,
        ..Config::default()
    })
    .unwrap();
    let n = if cfg!(miri) { 4 } else { 8193 };
    // All edges stay within the dead set, except in a separate rooted cycle.
    let keep = pair(42);
    for i in 0..n {
        drop(pair(i));
    }
    let r = collect_young();
    assert_eq!((r.reclaimed, r.retained), (n * 2, 2));
    assert_eq!(keep.next.borrow().as_ref().unwrap().id, 43);

    // An outgoing edge to an old target must still be decremented.
    let one = frame(0);
    one.next.set_edge(Some(&keep));
    drop((one, keep));
    assert_eq!(collect_young().reclaimed, 1);
    assert_eq!(force_collect().reclaimed, 2);

    // The same case with source and target in a single cohort.
    let target = pair(10);
    let source = frame(12);
    source.next.set_edge(Some(&target));
    drop(source);
    let r = force_collect();
    assert_eq!((r.retained, r.reclaimed), (2, 1));
    drop(target);
    assert_eq!(force_collect().reclaimed, 2);

    // Nontrivial storage, a leaf with Drop and a write-once edge.
    let holder = pair(15);
    drop(Gc::new(Resource {
        owner: holder.clone(),
        _io: Leaf(Counter),
    }));
    drop(Gc::new(vec![holder.clone()]));
    drop(Gc::new(OnceLock::from(holder.clone())));
    let r = force_collect();
    assert_eq!((r.retained, r.reclaimed), (2, 3));
    assert_eq!(DROPS.load(SeqCst), 1);
    drop(holder);
    assert_eq!(force_collect().reclaimed, 2);

    // Lost exclusive guards obscure outgoing references. Even when the
    // scanner sees no edges, normal drop glue must release that count.
    let old = frame(7);
    collect_young();
    let busy = frame(8);
    busy.next.set_edge(Some(&old));
    std::mem::forget(busy.next.borrow_mut());
    drop((busy, old));
    let r = collect_young();
    assert_eq!((r.reclaimed, r.busy, r.edges), (1, 1, 0));
    assert_eq!(force_collect().reclaimed, 1);
    let s = stats();
    assert_eq!(s.allocated, s.reclaimed);
    assert_eq!(s.allocated_bytes, s.reclaimed_bytes);
    assert_eq!((s.live, s.pending_bytes, s.quarantined), (0, 0, 0));
}
