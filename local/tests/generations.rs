use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use ygc::{collect_young, force_collect, Finalize, Gc, GcCell, GcCellRefMut, Trace};

thread_local!(static DROPPED: Cell<usize> = const { Cell::new(0) });

#[derive(Trace)]
struct Item(usize);

impl Finalize for Item {
    fn finalize(&self) {
        DROPPED.set(DROPPED.get() + 1);
    }
}

#[test]
fn old_to_young_with_stable_borrows() {
    let holder = Gc::new(GcCell::new(None));
    collect_young();
    *holder.borrow_mut() = Some(Gc::new(Item(3)));
    let guard = holder.borrow();
    let item: &Item = guard.as_deref().unwrap();
    let address = std::ptr::from_ref(item);
    collect_young();
    force_collect();
    assert_eq!(DROPPED.get(), 0);
    assert_eq!(item.0, 3);
    assert_eq!(Gc::as_ptr(guard.as_ref().unwrap()), address);
    drop(guard);
    holder.borrow_mut().take();
    collect_young();
    assert_eq!(DROPPED.get(), 0);
    force_collect();
    assert_eq!(DROPPED.get(), 1);
}

#[test]
fn promotion_during_write_and_projected_guard() {
    let holder = Gc::new(GcCell::new((0, vec![Gc::new(Item(2))])));
    {
        let mut edges = GcCellRefMut::map(holder.borrow_mut(), |pair| &mut pair.1);
        collect_young();
        edges.push(Gc::new(Item(3)));
        let mut edges = GcCellRefMut::filter_map(edges, |_| None::<&mut ()>).unwrap_err();
        force_collect();
        assert_eq!(edges[0].0 + edges[1].0, 5);
        edges.push(Gc::new(Item(4)));
    }
    collect_young();
    assert_eq!(holder.borrow().1[2].0, 4);
    assert_eq!(DROPPED.get(), 0);
    drop(holder);
    force_collect();
    assert_eq!(DROPPED.get(), 3);
}

#[test]
fn nested_cells_moved_between_owners_and_out() {
    let src = Gc::new(GcCell::new(vec![GcCell::new(Vec::<Gc<Item>>::new())]));
    let dest = Gc::new(GcCell::new(Vec::new()));
    force_collect();
    let moved = src.borrow_mut().pop().unwrap();
    dest.borrow_mut().push(moved);
    drop(src);
    force_collect();
    // The cell is in an external Vec buffer and its first host is gone.
    dest.borrow()[0].push(Gc::new(Item(27)));
    collect_young();
    assert_eq!(dest.borrow()[0].borrow()[0].0, 27);
    let mut moved = dest.borrow_mut().pop().unwrap();
    drop(dest);
    force_collect();
    moved.get_mut().push(Gc::new(Item(29)));
    collect_young();
    assert_eq!(moved.pop().unwrap().0, 29);
    assert_eq!(moved.into_inner()[0].0, 27);
    force_collect();
    assert_eq!(DROPPED.get(), 2);
}

#[test]
fn edge_operations_transfer_exactly_one_root() {
    let edges = Gc::new(GcCell::new(Vec::new()));
    force_collect();
    edges.push(Gc::new(Item(1)));
    edges.push(Gc::new(Item(2)));
    edges.swap_indices(0, 1);
    let replaced = edges.replace_at(0, Gc::new(Item(3)));
    collect_young();
    assert_eq!(replaced.0, 2);
    let popped = edges.pop().unwrap();
    assert_eq!(popped.0, 1);
    let sent = edges.pop().unwrap();
    assert_eq!(sent.0, 3);
    assert!(edges.pop().is_none());
    force_collect();
    assert_eq!(DROPPED.get(), 0);
    drop((popped, sent, replaced));
    force_collect();
    assert_eq!(DROPPED.get(), 3);
    let local = GcCell::new(vec![]);
    local.push(Gc::new(Item(8)));
    assert_eq!(local.replace_at(0, Gc::new(Item(9))).0, 8);
    assert_eq!(local.pop().unwrap().0, 9);
    force_collect();
    assert_eq!(DROPPED.get(), 5);
}

#[test]
fn panic_restores_dynamic_borrow_and_edge_state() {
    let edges = Gc::new(GcCell::new(vec![Gc::new(Item(17))]));
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _projected = GcCellRefMut::map(edges.borrow_mut(), |_: &mut _| -> &mut () {
            panic!("projection failed");
        });
    }))
    .is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _projected = GcCellRefMut::filter_map(edges.borrow_mut(), |_| -> Option<&mut ()> {
            panic!("projection failed");
        });
    }))
    .is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| edges.swap_indices(0, 2))).is_err());
    let reader = edges.borrow();
    assert!(catch_unwind(AssertUnwindSafe(|| edges.pop())).is_err());
    drop(reader);
    collect_young();
    assert_eq!(edges.pop().unwrap().0, 17);
    force_collect();
    assert_eq!(DROPPED.get(), 1);
}

#[test]
fn one_word_handles_and_thin_roots_crossing_multiple_pages() {
    assert_eq!(std::mem::size_of::<Gc<u64>>(), std::mem::size_of::<usize>());
    let mut values = (0..193).map(|i| Some(Gc::new(Item(i)))).collect::<Vec<_>>();
    for item in values.iter_mut().step_by(2) {
        *item = None;
    }
    force_collect();
    assert_eq!(DROPPED.get(), 97);
    for (i, item) in values.iter_mut().enumerate() {
        let node = item.get_or_insert_with(|| Gc::new(Item(i)));
        assert_eq!(node.0, i);
    }
    collect_young();
    assert_eq!(DROPPED.get(), 97);
    drop(values);
    force_collect();
    assert_eq!(DROPPED.get(), 290);
    #[cfg(feature = "unstable-stats")]
    assert_eq!(ygc::metrics().reserved_bytes, 0);
}

#[test]
fn page_alignment_zst_and_oversize() {
    #[repr(align(4096))]
    #[derive(Trace, Finalize)]
    struct Aligned(u8);

    let a = Gc::new(Aligned(3));
    let z = Gc::new(());
    let b: Gc<Aligned> = Gc::from(Box::new(Aligned(7)));
    let big: Gc<[u8; 40000]> = Gc::from(Box::new([18; 40000]));
    let z = Gc::into_raw(z);
    let raw = Gc::into_raw(b);
    force_collect();
    assert_eq!(raw.addr() % 4096, 0);
    let b = unsafe { Gc::from_raw(raw) };
    let _z = unsafe { Gc::from_raw(z) };
    assert_eq!(a.0 + b.0, 10);
    assert_eq!(big[39999], 18);
}

#[test]
fn deep_chain_uses_bounded_machine_stack() {
    #[derive(Trace, Finalize)]
    struct Link(Option<Gc<Link>>);
    let run = || {
        let length = if cfg!(miri) { 128 } else { 200_000 };
        let mut tail = None;
        for _ in 0..length {
            tail = Some(Gc::new(Link(tail)));
        }
        force_collect();
        let mut count = 0;
        let mut cursor = tail.as_deref();
        while let Some(node) = cursor {
            count += 1;
            cursor = node.0.as_deref();
        }
        assert_eq!(count, length);
        drop(tail);
        force_collect();
    };
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "unstable-stats")]
#[test]
fn minor_only_traces_dirty_sources_once() {
    let roots: Vec<_> = (0..80).map(|_| Gc::new(GcCell::new(Vec::new()))).collect();
    force_collect();
    let before = ygc::metrics();
    for i in 0..12 {
        roots[31].push(Gc::new(Item(i)));
    }
    collect_young();
    let after = ygc::metrics();
    assert_eq!(after.remembered_objects - before.remembered_objects, 1);
    assert_eq!(after.traced_objects - before.traced_objects, 13);
    collect_young();
    assert_eq!(ygc::metrics().traced_objects, after.traced_objects);
}

#[cfg(all(feature = "unstable-config", feature = "unstable-stats"))]
#[test]
fn automatic_minor_major_and_independent_threads() {
    std::thread::spawn(|| {
        ygc::configure(|config| config.threshold = 32);
        let survivor = Gc::new(Item(0));
        for i in 1..100 {
            drop(Gc::new(Item(i)));
        }
        let m = ygc::metrics();
        assert!(m.major_collections > 0 && m.minor_collections > 0);
        assert_eq!(survivor.0, 0);
        force_collect();
        assert_eq!(DROPPED.get(), 99);
    })
    .join()
    .unwrap();
    assert_eq!(DROPPED.get(), 0);
    assert_eq!(ygc::metrics().live_objects, 0);
}

#[test]
fn cached_temporary_roots_are_exact_when_the_collector_observes_them() {
    let list = Gc::new(GcCell::new(vec![Gc::new(Item(41)), Gc::new(Item(42))]));
    for _ in 0..5 {
        list.borrow_mut().swap(0, 1);
    }
    // Root 41 moves to the stack. Root 42 returns to the managed list.
    let escaped = list.borrow_mut().pop().unwrap();
    drop(list);
    collect_young();
    assert_eq!(DROPPED.get(), 1);
    assert_eq!(escaped.0, 41);
    drop(escaped);
    force_collect();
    assert_eq!(DROPPED.get(), 2);
}

#[test]
fn cached_edge_cannot_keep_a_dead_cycle_alive() {
    #[derive(Trace, Finalize)]
    struct Ring(GcCell<Vec<Gc<Ring>>>, Item);
    let a = Gc::new(Ring(GcCell::new(Vec::new()), Item(1)));
    let b = Gc::new(Ring(GcCell::new(vec![a.clone()]), Item(2)));
    a.0.push(b);
    force_collect();
    for _ in 0..4 {
        drop(a.0.borrow_mut());
    }
    drop(a);
    force_collect();
    assert_eq!(DROPPED.get(), 2);
}

#[test]
fn dedicated_pages_can_be_removed_in_any_order() {
    let keep = Gc::new([1u64; 3000]);
    let mut pool = vec![];
    for i in 1..8 {
        let v = Gc::new([i as u64; 3000]);
        if i % 2 == 0 {
            pool.push(v);
        }
        let _small = Gc::new(i);
    }
    collect_young();
    force_collect();
    for _ in 0..3 {
        let _garbage = Gc::new([4u16; 12288]);
    }
    collect_young();
    assert_eq!(keep[2999], 1);
    assert_eq!(pool[1][111], 4);
    drop((keep, pool));
    force_collect();
    #[cfg(feature = "unstable-stats")]
    assert_eq!(ygc::metrics().reserved_bytes, 0);
}

#[test]
fn borrowed_edges_in_vectors_arrays_and_optional_cells() {
    let array = Gc::new(GcCell::new([const { None }; 8]));
    let list = Gc::new(GcCell::new(Vec::<Gc<Item>>::new()));
    let single = Gc::new(GcCell::new(None));
    force_collect();
    let target = Gc::new(Item(5));
    list.push_ref(&target);
    list.set_edge(0, &Gc::new(Item(6)));
    array.set_edge(7, Some(&target));
    single.set_edge(Some(&list.borrow()[0]));
    drop(target);
    collect_young();
    assert_eq!(DROPPED.get(), 0);
    assert_eq!(array.borrow()[7].as_ref().unwrap().0, 5);
    assert_eq!(single.borrow().as_ref().unwrap().0, 6);
    array.set_edge(7, None);
    list.set_edge(0, single.borrow().as_ref().unwrap());
    single.set_edge(None);
    force_collect();
    assert_eq!(DROPPED.get(), 1);
    assert_eq!(list.borrow()[0].0, 6);
    let local = GcCell::new(Vec::new());
    local.push_ref(&list.borrow()[0]);
    drop(list);
    force_collect();
    assert_eq!(local.borrow()[0].0, 6);
    let target = Gc::new(Item(7));
    local.set_edge(0, &target);
    assert!(catch_unwind(AssertUnwindSafe(|| local.set_edge(0, &local.borrow()[0]))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| local.set_edge(10, &target))).is_err());
    drop(target);
    force_collect();
    assert_eq!(DROPPED.get(), 2);
    assert_eq!(local.into_inner()[0].0, 7);
    force_collect();
    assert_eq!(DROPPED.get(), 3);
}

#[test]
fn thread_exit_collects_an_unreachable_cycle_during_a_snapshot() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static FINALIZED: AtomicUsize = AtomicUsize::new(0);
    #[derive(Trace)]
    struct Local(GcCell<Option<Gc<Local>>>);
    impl Finalize for Local {
        fn finalize(&self) {
            FINALIZED.fetch_add(1, Ordering::Relaxed);
        }
    }
    std::thread::spawn(|| {
        let node = Gc::new(Local(GcCell::new(None)));
        node.0.set_edge(Some(&node));
        let other = Gc::new(17u32);
        assert!(!ygc::collect_step(1));
        drop((other, node));
    })
    .join()
    .unwrap();
    assert_eq!(FINALIZED.load(Ordering::Relaxed), 1);
}

#[test]
#[cfg(feature = "unstable-stats")]
fn old_targets_do_not_dirty_single_edge_updates() {
    let sink = Gc::new(GcCell::new(Vec::new()));
    let left = Gc::new(Item(1));
    let right = Gc::new(Item(2));
    force_collect();
    let before = ygc::metrics();
    sink.push(left.clone());
    sink.push_ref(&right);
    sink.set_edge(0, &right);
    drop(sink.replace_at(1, left.clone()));
    collect_young();
    assert_eq!(ygc::metrics().remembered_objects, before.remembered_objects);
    sink.set_edge(0, &Gc::new(Item(3)));
    sink.push(Gc::new(Item(4)));
    collect_young();
    assert_eq!(
        ygc::metrics().remembered_objects,
        before.remembered_objects + 1
    );
    assert_eq!(sink.borrow()[0].0 + sink.borrow()[2].0, 7);
    drop((sink, left, right));
    force_collect();
    assert_eq!(DROPPED.get(), 4);
}
