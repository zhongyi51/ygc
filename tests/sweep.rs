//! Interleave the mutator, nursery and explicit collections with pages
//! whose finalizers have run but whose payloads are not yet destroyed.
#![cfg(feature = "unstable-stats")]

use std::cell::{Cell, RefCell};
use std::panic::catch_unwind;
use ygc::{
    collect_step, collect_young, finalizer_safe, force_collect, metrics, Finalize, Gc, GcCell,
    Trace,
};

thread_local! {
    static FINALIZED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static DROPPED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static FAIL: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Record {
    id: usize,
    next: GcCell<Option<Gc<Record>>>,
}

impl Record {
    fn make(id: usize) -> Gc<Self> {
        Gc::new(Self {
            id,
            next: GcCell::new(None),
        })
    }
}

impl Finalize for Record {
    fn finalize(&self) {
        assert!(finalizer_safe());
        if let Some(child) = &*self.next.borrow() {
            assert_ne!(child.id, usize::MAX);
        }
        FINALIZED.with_borrow_mut(|v| v.push(self.id));
    }
}

// SAFETY: next is the only managed field. Drop never follows it.
unsafe impl Trace for Record {
    ygc::custom_trace!(this, mark(&this.next));
}

impl Drop for Record {
    fn drop(&mut self) {
        assert!(!finalizer_safe());
        DROPPED.with_borrow_mut(|v| v.push(self.id));
        if FAIL.get() == Some(self.id) {
            FAIL.set(None);
            panic!("intentional panic in deferred Drop");
        }
    }
}

const N: usize = 195;

fn start() -> Gc<Record> {
    let mut values: Vec<_> = (0..N).map(Record::make).collect();
    // Dead objects in different pages point at one another.
    values[1].next.set_edge(Some(&values[N - 1]));
    values[N - 1].next.set_edge(Some(&values[1]));
    force_collect();
    let root = values.swap_remove(0);
    drop(values);
    let n = metrics().major_collections;
    assert!(!collect_step(1));
    assert_eq!(metrics().major_collections, n);
    assert_eq!(metrics().live_objects, 1);
    assert_eq!(metrics().pending_drops, N - 1);
    assert!(metrics().pending_drop_bytes > 0);
    assert_eq!(FINALIZED.with_borrow(Vec::len), N - 1);
    assert!(DROPPED.with_borrow(Vec::is_empty));
    root
}

fn check_drained(total: usize) {
    let mut finalized = FINALIZED.take();
    let mut dropped = DROPPED.take();
    finalized.sort_unstable();
    dropped.sort_unstable();
    assert!(finalized.iter().copied().eq(0..total));
    assert_eq!(dropped, finalized);
    assert_eq!(metrics().live_objects, 0);
    assert_eq!(metrics().pending_drops, 0);
    assert_eq!(metrics().pending_drop_bytes, 0);
    assert_eq!(metrics().reserved_bytes, 0);
    assert_eq!(ygc::stats().bytes_allocated, 0);
}

#[test]
fn quarantined_pages_keep_survivors_and_new_edges() {
    let root = start();
    let initial = metrics();
    // Cannot allocate into the partly occupied but quarantined first page.
    root.next.set_edge(Some(&Record::make(N)));
    assert!(metrics().page_allocations > initial.page_allocations);
    assert!(!collect_step(1));
    let first = metrics();
    assert!((1..=64).contains(&(initial.pending_drops - first.pending_drops)));
    // The sweep must not have cleared root's remembered bit.
    collect_young();
    assert_eq!(root.next.borrow().as_ref().unwrap().id, N);
    let after_minor = metrics();
    assert_eq!(after_minor.live_objects, 2);
    assert_eq!(first.pending_drops, after_minor.pending_drops);
    // Reuse a released slot while some other pages are still quarantined.
    let new = Record::make(N + 1);
    assert_eq!(metrics().page_allocations, after_minor.page_allocations);
    let guard = root.next.borrow();
    let borrowed: &Record = guard.as_deref().unwrap();
    loop {
        let before = metrics().pending_drops;
        let done = collect_step(2);
        assert!((1..=65).contains(&(before - metrics().pending_drops)));
        assert_eq!(borrowed.id, N);
        if done {
            break;
        }
    }
    assert_eq!(metrics().pending_drops, 0);
    assert_eq!(metrics().major_collections, initial.major_collections + 1);
    assert_eq!(
        metrics().incremental_collections,
        initial.incremental_collections + 1
    );
    assert_eq!(DROPPED.with_borrow(Vec::len), N - 1);
    drop(guard);
    drop((new, root));
    force_collect();
    check_drained(N + 2);
}

#[test]
fn force_collect_drains_before_tracing_again() {
    let root = start();
    assert!(!collect_step(1));
    drop(root);
    force_collect();
    check_drained(N);
}

#[test]
fn panic_drains_all_pages_before_unwinding() {
    let root = start();
    FAIL.set(Some(2));
    assert!(catch_unwind(|| collect_step(1)).is_err());
    assert!(finalizer_safe());
    assert_eq!(DROPPED.with_borrow(Vec::len), N - 1);
    assert_eq!(metrics().pending_drops, 0);
    assert_eq!(root.id, 0);
    drop(root);
    drop(Record::make(N));
    force_collect();
    check_drained(N + 1);
}

#[test]
fn nursery_removal_and_sweeping_both_update_page_indices() {
    let root = start();
    // swap_remove may move a nursery page as well as a quarantined page.
    let keep = Gc::new([3u64; 2600]);
    // Collect immediately after large allocations so the next reserve
    // does not automatically perform a large sweep slice.
    collect_young();
    drop(Gc::new([5u64; 2600]));
    collect_young();
    let live = Record::make(N);
    collect_young();
    assert_eq!(keep[2599], 3);
    assert!(!collect_step(65));
    drop(Gc::new([8u64; 2600]));
    while !collect_step(1) {}
    collect_young();
    assert_eq!(live.id, N);
    assert_eq!(keep[0], 3);
    drop((root, keep, live));
    force_collect();
    check_drained(N + 1);
}

#[test]
#[cfg(feature = "unstable-config")]
fn automatic_sweep_still_finishes_after_disabling_scheduling() {
    let root = start();
    ygc::set_incremental(false);
    ygc::configure(|c| c.threshold = 1);
    for i in N..N + 4 {
        drop(Record::make(i));
    }
    assert_eq!(metrics().pending_drops, 0);
    assert!(metrics().sweep_slices > 0);
    drop(root);
    force_collect();
    check_drained(N + 4);
}

#[test]
fn resurrection_closes_over_targets_before_any_page_is_detached() {
    thread_local!(static SAVED: RefCell<Option<Gc<Vec<u8>>>> = const { RefCell::new(None) });
    #[derive(Trace)]
    struct Save(Gc<Vec<u8>>);
    impl Finalize for Save {
        fn finalize(&self) {
            SAVED.set(Some(self.0.clone()));
        }
    }
    let mut all = (0..130)
        .map(|_| Gc::new(String::from("garbage")))
        .collect::<Vec<_>>();
    let save = Gc::new(Save(Gc::new(vec![42u8; 100])));
    force_collect();
    all.clear();
    drop(save);
    let before = metrics().remarks;
    assert!(!collect_step(1));
    assert_eq!(metrics().remarks, before + 1);
    // The vector has no other root and cannot be put in the sweep queue.
    assert_eq!(metrics().pending_drops, 131);
    let saved = SAVED.take().unwrap();
    assert_eq!(saved[99], 42);
    while !collect_step(1) {
        collect_young();
        assert_eq!(saved[0], 42);
    }
    drop(saved);
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}

// Force many formerly full pages to become reusable one at a time. Some
// are still quarantined when the first ones are filled and emptied again.
#[test]
fn partial_pages_reenter_their_own_pool_exactly_once() {
    // Both slot types fit 64 objects per page. Keep the total below
    // the automatic collection threshold, even between manual steps.
    let pages = if cfg!(miri) { 5 } else { 24 };
    let n = pages * 64;
    let mut a = Vec::new();
    let mut b = Vec::new();
    for i in 0..n {
        a.push(Gc::new((i, String::new())));
        b.push(Gc::new((String::new(), i)));
    }
    force_collect();
    let original = metrics().page_allocations;
    a.retain(|item| item.0 % 64 == 0);
    b.retain(|item| item.1 % 64 == 1);
    assert!(!collect_step(usize::MAX));
    assert_eq!(metrics().pending_drops, n * 2 - pages * 2);
    // Free a page of each type. Temporarily fill a few of the holes.
    assert!(!collect_step(1));
    assert!(!collect_step(1));
    for i in 0usize..24 {
        drop(Gc::new((i, String::new())));
        drop(Gc::new((String::new(), i)));
    }
    collect_young();
    assert_eq!(metrics().page_allocations, original);
    while !collect_step(7) {}
    assert_eq!(metrics().pending_drops, 0);
    let mut left = Vec::new();
    let mut right = Vec::new();
    for i in 0..(n - pages) {
        left.push(Gc::new((i, String::new())));
        right.push(Gc::new((String::new(), i)));
    }
    assert_eq!(metrics().page_allocations, original);
    assert_eq!(metrics().live_objects, 2 * n);
    for (i, (x, y)) in left.iter().zip(&right).enumerate() {
        assert_eq!(x.0, i);
        assert_eq!(y.1, i);
    }
    // Rebuild availability with all original pages partially occupied.
    drop((left, right));
    force_collect();
    assert_eq!(metrics().live_objects, pages * 2);
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x.0, i * 64);
        assert_eq!(y.1, i * 64 + 1);
    }
    drop((a, b));
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}
