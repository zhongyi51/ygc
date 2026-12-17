//! Only plain integer graphs may leave the owner thread.
#![cfg(all(feature = "concurrent", feature = "unstable-stats"))]

use std::cell::{Cell, RefCell};
use std::panic::catch_unwind;
use std::rc::Rc;
use std::thread;
use ygc::{
    collect_step, collect_young, force_collect, metrics, set_concurrent_marking, Finalize, Gc,
    GcCell, Trace,
};

fn finish() {
    for _ in 0..2048 {
        if collect_step(5) {
            return;
        }
    }
    panic!("incremental cycle did not finish");
}

thread_local! {
    static FINAL: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Trace)]
struct Node {
    id: u32,
    edges: GcCell<Vec<Gc<Node>>>,
}

impl Node {
    fn new(id: u32) -> Gc<Self> {
        Gc::new(Self {
            id,
            edges: GcCell::default(),
        })
    }
}

impl Finalize for Node {
    fn finalize(&self) {
        // All children, even those about to die, must still be readable.
        for child in self.edges.borrow().iter() {
            assert_ne!(child.id, u32::MAX);
        }
        FINAL.with_borrow_mut(|v| v.push(self.id));
    }
}

#[test]
fn cached_edges_are_invalidated_by_removals_reuse_and_writers() {
    set_concurrent_marking(true);
    let root = Node::new(1);
    root.edges.push(Node::new(2));
    force_collect();
    finish();
    let initial = metrics();
    finish();
    assert!(metrics().cached_pages > initial.cached_pages);
    assert_eq!(metrics().captured_pages, initial.captured_pages);
    drop(root.edges.pop());
    finish();
    assert_eq!(FINAL.take(), vec![2]);
    root.edges.push(Node::new(3));
    finish();
    assert_eq!(root.edges.borrow()[0].id, 3);
    // Keep an exclusive borrow open through a capture. Its contents
    // are external roots while the worker sees no outgoing row.
    let mut edges = root.edges.borrow_mut();
    edges.push(Node::new(4));
    finish();
    drop(edges);
    finish();
    assert!(FINAL.take().is_empty());
    assert_eq!(root.edges.borrow()[1].id, 4);
    drop(root);
    finish();
    let mut dead = FINAL.take();
    dead.sort_unstable();
    assert_eq!(dead, vec![1, 3, 4]);
    assert_eq!(metrics().reserved_bytes, 0);
    assert!(metrics().concurrent_jobs > 0);
    set_concurrent_marking(false);
}

#[test]
fn borrowed_insertion_and_minor_while_snapshot_in_flight() {
    set_concurrent_marking(true);
    let sink = Node::new(1);
    let source = Node::new(2);
    source.edges.push(Node::new(3));
    force_collect();
    assert!(!collect_step(usize::MAX)); // submit, do not consume the response yet
    sink.edges.push_ref(&source.edges.borrow()[0]);
    // Directly overwrite the unscanned source, so there is no extra root.
    source.edges.set_edge(0, &source);
    drop(source);
    sink.edges.push(Node::new(4));
    collect_young();
    let guard = sink.edges.borrow();
    let borrowed: &Node = &guard[0];
    finish();
    assert_eq!(borrowed.id, 3);
    assert_eq!(guard[1].id, 4);
    finish();
    assert_eq!(FINAL.take(), vec![2]);
    assert_eq!(borrowed.id, 3);
    drop(guard);
    drop(sink);
    force_collect();
    assert_eq!(metrics().live_objects, 0);
}

#[test]
fn cancel_during_capture_and_in_flight_results_cannot_mark_reused_pages() {
    set_concurrent_marking(true);
    let items: Vec<_> = (0..135).map(Node::new).collect();
    force_collect();
    assert!(!collect_step(1));
    force_collect();
    assert!(!collect_step(usize::MAX));
    drop(items);
    force_collect();
    assert_eq!(FINAL.take().len(), 135);
    for i in 0..4 {
        let other = Node::new(1000 + i);
        other.edges.push_ref(&other);
        finish();
        assert_eq!(other.id, 1000 + i);
        // A busy worker may also trigger an immediate local replay.
        collect_step(usize::MAX);
        set_concurrent_marking(false);
        drop(other);
        finish();
        assert_eq!(FINAL.take(), vec![1000 + i]);
        set_concurrent_marking(true);
    }
    assert_eq!(metrics().reserved_bytes, 0);
}

struct Local {
    owner: thread::ThreadId,
    counter: Rc<Cell<u32>>,
}

impl Local {
    fn record(&self) {
        assert_eq!(thread::current().id(), self.owner);
        self.counter.set(self.counter.get() + 1);
    }
}

impl Finalize for Local {
    fn finalize(&self) {
        self.record();
    }
}

// SAFETY: neither field contains a managed edge.
unsafe impl Trace for Local {
    unsafe fn root(&self) {}
    unsafe fn unroot(&self) {}
    unsafe fn trace(&self) {
        self.record();
    }
    fn finalize_glue(&self) {
        self.finalize();
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        self.record();
    }
}

#[test]
fn non_send_trace_finalize_and_drop_run_only_on_owner() {
    set_concurrent_marking(true);
    let counter = Rc::new(Cell::new(0));
    let local = Gc::new(Local {
        owner: thread::current().id(),
        counter: counter.clone(),
    });
    finish();
    let before = counter.get();
    assert!(before > 0);
    drop(local);
    finish();
    assert_eq!(counter.get(), before + 2);
    assert_eq!(Rc::strong_count(&counter), 1);
}

#[test]
fn panic_in_capture_cannot_reuse_incomplete_rows() {
    thread_local!(static FAIL: Cell<bool> = const { Cell::new(false) });
    struct Sometimes(Gc<u64>);
    impl Finalize for Sometimes {}
    unsafe impl Trace for Sometimes {
        ygc::custom_trace!(this, {
            mark(&this.0);
            if FAIL.replace(false) {
                panic!("capture aborted");
            }
        });
    }
    set_concurrent_marking(true);
    let live = Gc::new(Sometimes(Gc::new(91)));
    force_collect();
    FAIL.set(true);
    assert!(catch_unwind(|| collect_step(usize::MAX)).is_err());
    collect_young(); // full recovery
    finish();
    assert_eq!(*live.0, 91);
    drop(live);
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}

#[test]
fn edge_to_a_post_snapshot_allocation_is_recorded_next_round() {
    set_concurrent_marking(true);
    let roots: Vec<_> = (0..130).map(Node::new).collect();
    force_collect();
    assert!(!collect_step(1)); // capture first page
    let future = Node::new(500);
    roots[0].edges.push_ref(&future);
    roots[129].edges.push(future);
    collect_young();
    finish();
    drop(roots[0].edges.pop());
    finish();
    assert_eq!(roots[129].edges.borrow()[0].id, 500);
    // Removal on a cached page must be reflected even without allocation.
    drop(roots[129].edges.pop());
    finish();
    assert_eq!(FINAL.take(), vec![500]);
    drop(roots);
    force_collect();
}

fn finish_large_cycle() {
    for _ in 0..4096 {
        if collect_step(1024) {
            return;
        }
    }
    panic!("large snapshot did not complete");
}

#[test]
#[cfg_attr(miri, ignore = "large graph phase change")]
fn a_hot_graph_can_become_cold_and_reuse_fresh_rows_again() {
    let old = Gc::new(17_u64);
    let hosts: Vec<_> = (0..4096)
        .map(|_| Gc::new(GcCell::new(Some(old.clone()))))
        .collect();
    drop(old);
    force_collect();
    set_concurrent_marking(true);
    finish_large_cycle();
    assert_eq!(metrics().concurrent_skipped, 1);
    finish_large_cycle();
    assert_eq!(metrics().concurrent_jobs, 1);
    let next = Gc::new(31_u64);
    for host in &hosts {
        host.set_edge(Some(&next));
    }
    drop(next);
    collect_young();
    let before = metrics();
    finish_large_cycle();
    assert_eq!(metrics().concurrent_skipped, before.concurrent_skipped + 1);
    assert_eq!(metrics().captured_pages, before.captured_pages);
    assert_eq!(metrics().live_objects, hosts.len() + 1);
    finish_large_cycle();
    assert!(metrics().captured_pages > before.captured_pages);
    let after = metrics();
    finish_large_cycle();
    assert!(metrics().cached_pages > after.cached_pages);
    assert_eq!(metrics().captured_pages, after.captured_pages);
    for host in &hosts {
        assert_eq!(**host.borrow().as_ref().unwrap(), 31);
    }
    drop(hosts);
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}

#[test]
#[cfg(feature = "unstable-config")]
#[cfg_attr(miri, ignore = "long automatic scheduling stress")]
fn repeated_snapshots_across_bulk_promotions_and_large_page_retirement() {
    #[derive(Trace, Finalize)]
    struct Link(u32, Option<Gc<Link>>);

    ygc::configure(|cfg| cfg.threshold = usize::MAX);
    let chain = (0..16384).fold(None, |prev, i| Some(Gc::new(Link(i, prev))));
    let anchor: &Link = chain.as_deref().unwrap();
    let table: Vec<_> = (0..512)
        .map(|_| Gc::new(GcCell::new(None::<Gc<u64>>)))
        .collect();
    force_collect();
    set_concurrent_marking(true);
    ygc::configure(|cfg| cfg.threshold = 4096);
    for round in 0..96 {
        for i in 0..2048 {
            let slot = &table[i % table.len()];
            let value = Gc::new((round * 2048 + i) as u64);
            if i % 7 == 0 {
                *slot.borrow_mut() = Some(value);
            } else {
                slot.set_edge(Some(&value));
            }
        }
        collect_step(64);
        if round % 5 == 0 {
            drop(Gc::new([7_u8; 32768]));
            collect_young();
        }
        if round % 19 == 0 {
            force_collect();
        }
        finish_large_cycle();
        for (i, slot) in table.iter().enumerate() {
            let guard = slot.borrow();
            let r: &u64 = guard.as_deref().unwrap();
            assert_eq!(*r, (round * 2048 + 1536 + i) as u64);
        }
        let mut cursor = Some(anchor);
        for expected in (0..16384).rev() {
            let current = cursor.unwrap();
            assert_eq!(current.0, expected);
            cursor = current.1.as_deref();
        }
        assert!(cursor.is_none());
    }
    let m = metrics();
    assert!(m.bulk_promotions > 0);
    assert!(m.concurrent_jobs > 32);
    assert!(m.cached_pages > m.captured_pages);
    assert!(m.incremental_collections >= 96);
    drop((chain, table));
    force_collect();
    assert_eq!(metrics().live_objects, 0);
    assert_eq!(metrics().pending_drops, 0);
    assert_eq!(metrics().reserved_bytes, 0);
}

#[test]
fn finalization_can_resurrect_a_cached_target_on_the_owner() {
    thread_local!(static SAVED: RefCell<Option<Gc<Node>>> = const { RefCell::new(None) });
    #[derive(Trace)]
    struct Rescue(Gc<Node>);
    impl Finalize for Rescue {
        fn finalize(&self) {
            SAVED.set(Some(self.0.clone()));
        }
    }
    set_concurrent_marking(true);
    let parent = Node::new(11);
    parent.edges.push(Node::new(12));
    let rescue = Gc::new(Rescue(parent));
    finish();
    finish();
    drop(rescue);
    finish();
    assert!(metrics().remarks > 0);
    let revived = SAVED.take().unwrap();
    assert_eq!(revived.edges.borrow()[0].id, 12);
    revived.edges.push(Node::new(13));
    finish();
    assert_eq!(revived.edges.borrow()[1].id, 13);
    drop(revived);
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}

#[test]
fn thread_exit_cancels_the_job_and_finalizes_locally() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    #[derive(Trace)]
    struct Item;
    impl Finalize for Item {
        fn finalize(&self) {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
    }
    thread::spawn(|| {
        set_concurrent_marking(true);
        let item = Gc::new(Item);
        assert!(!collect_step(usize::MAX));
        assert_eq!(metrics().concurrent_jobs, 1);
        drop(item);
    })
    .join()
    .unwrap();
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
}
