use std::cell::Cell;
use std::panic::catch_unwind;
use ygc::{collect_step, collect_young, force_collect, Finalize, Gc, GcCell, Trace};

thread_local! {
    static DONE: Cell<usize> = const { Cell::new(0) };
}

#[derive(Trace)]
struct Watch(u32);
impl Finalize for Watch {
    fn finalize(&self) {
        DONE.set(DONE.get() + 1);
    }
}

#[test]
fn transfer_from_unscanned_object_to_scanned_object() {
    // Initial root pages are scanned in allocation order.
    let dst = Gc::new(GcCell::new(None));
    let src = Gc::new(GcCell::new(vec![Gc::new(Watch(7))]));
    force_collect();
    assert!(!collect_step(1));
    *dst.borrow_mut() = src.pop();
    drop(src);
    collect_young();
    while !collect_step(1) {}
    assert_eq!(DONE.get(), 0);
    assert_eq!(dst.borrow().as_ref().unwrap().0, 7);
    drop(dst);
    force_collect();
    assert_eq!(DONE.get(), 1);
}

#[test]
fn new_objects_and_several_minors_between_mark_slices() {
    let roots = (0..130).map(Gc::new).collect::<Vec<Gc<u32>>>();
    let src = Gc::new(GcCell::new(vec![Gc::new(Watch(18))]));
    force_collect();
    assert!(!collect_step(1));
    let promoted = Gc::new(GcCell::new(vec![src.pop().unwrap()]));
    for i in 0..4 {
        promoted.push(Gc::new(Watch(i)));
        drop(Gc::new(Watch(i + 20)));
        collect_young();
    }
    assert_eq!(DONE.get(), 4);
    while !collect_step(1) {}
    assert_eq!(DONE.get(), 4);
    assert_eq!(promoted.borrow()[0].0, 18);
    assert_eq!(*roots[120], 120);
    drop(promoted);
    force_collect();
    assert_eq!(DONE.get(), 9);
}

#[test]
fn force_collect_overrides_in_flight_snapshot() {
    let live = (0..130).map(|i| Gc::new(Watch(i))).collect::<Vec<_>>();
    force_collect();
    assert!(!collect_step(1));
    drop(live);
    force_collect();
    assert_eq!(DONE.get(), 130);
    assert!(collect_step(1));
}

#[test]
fn snapshot_does_not_need_stack_maps() {
    let src = Gc::new(GcCell::new(vec![Gc::new(Watch(12))]));
    let guards = (0..75).map(Gc::new).collect::<Vec<Gc<u32>>>();
    let borrowed = src.borrow();
    let item: &Watch = &borrowed[0];
    assert!(!collect_step(1));
    // No owning clone of 'item' exists here.
    while !collect_step(1) {}
    assert_eq!(item.0, 12);
    assert_eq!(*guards[11], 11);
}

#[test]
fn snapshot_preserves_references_across_open_writes() {
    let owner = Gc::new(GcCell::new(vec![Gc::new(Watch(33))]));
    let mut active = owner.borrow_mut();
    force_collect();
    assert!(!collect_step(1));
    active.push(Gc::new(Watch(34)));
    collect_young();
    drop(active);
    while !collect_step(1) {}
    assert_eq!(DONE.get(), 0);
    assert_eq!(owner.borrow()[1].0, 34);
}

thread_local!(static FAIL: Cell<bool> = const { Cell::new(false) });
struct BrokenTrace;
impl Finalize for BrokenTrace {}
unsafe impl Trace for BrokenTrace {
    unsafe fn root(&self) {}
    unsafe fn unroot(&self) {}
    unsafe fn trace(&self) {
        if FAIL.replace(false) {
            panic!("interrupted mark")
        }
    }
    fn finalize_glue(&self) {}
}

#[test]
fn aborted_incremental_trace_falls_back_to_full() {
    let err = Gc::new(BrokenTrace);
    let alive = Gc::new(Watch(9));
    force_collect();
    FAIL.set(true);
    assert!(catch_unwind(|| collect_step(1)).is_err());
    drop(err);
    assert!(collect_step(1));
    assert_eq!(alive.0, 9);
}

#[cfg(all(feature = "unstable-config", feature = "unstable-stats"))]
#[test]
#[cfg_attr(miri, ignore = "large automatic scheduling stress")]
fn automatic_incremental_cycles_make_progress() {
    ygc::configure(|c| c.threshold = 16 * 1024);
    let roots = (0..20000).map(|i| Gc::new(Watch(i))).collect::<Vec<_>>();
    for _ in 0..60000 {
        drop(Gc::new(Watch(1)))
    }
    assert!(ygc::metrics().incremental_collections > 0);
    assert!(ygc::metrics().mark_slices > ygc::metrics().incremental_collections);
    assert_eq!(roots[19999].0, 19999);
    force_collect();
    assert_eq!(DONE.get(), 60000);
}

#[test]
fn borrowed_insertion_shades_an_unrooted_white_target() {
    // The sink (first allocated page) is already black, but the source is
    // still gray. No Gc clone or temporary root covers the transferred target.
    let sink = Gc::new(GcCell::new(Vec::<Gc<Watch>>::new()));
    let src = Gc::new(GcCell::new(Some(Gc::new(Watch(77)))));
    force_collect();
    assert!(!collect_step(1));
    sink.push_ref(src.borrow().as_ref().unwrap());
    src.set_edge(None);
    drop(src);
    collect_young();
    while !collect_step(1) {}
    assert_eq!(DONE.get(), 0);
    assert_eq!(sink.borrow()[0].0, 77);
    drop(sink);
    force_collect();
    assert_eq!(DONE.get(), 1);
}

#[test]
fn tiny_time_slices_progress_through_mark_and_drop() {
    use std::time::Duration;
    let live: Vec<_> = (0..130).map(|i| Gc::new(Watch(i))).collect();
    let dead: Vec<_> = (0..130).map(|i| Gc::new(Watch(i))).collect();
    force_collect();
    drop(dead);
    let mut calls = 0;
    while !ygc::collect_step_for(Duration::from_nanos(1)) {
        calls += 1;
        assert!(calls < 270);
        assert_eq!(live[16].0, 16);
    }
    assert_eq!(DONE.get(), 130);
    assert_eq!(live[28].0, 28);
    #[cfg(feature = "unstable-stats")]
    assert_eq!(ygc::metrics().pending_drops, 0);
    assert!(catch_unwind(|| ygc::collect_step_for(Duration::ZERO)).is_err());
    #[cfg(feature = "unstable-config")]
    {
        assert!(catch_unwind(|| ygc::set_slice_target(Some(Duration::ZERO))).is_err());
        ygc::set_slice_target(Some(Duration::from_micros(50)));
        assert!(!collect_step(1));
        ygc::set_slice_target(None);
    }
    force_collect();
    assert_eq!(DONE.get(), 130);
}

#[test]
fn a_broad_frontier_survives_requeue_and_cancellation() {
    // Eight source pages, each with an edge to the same target page.
    // On the next cycle a different set of sources becomes unreachable.
    let children: Vec<_> = (0..8).map(|i| Gc::new(Watch(i))).collect();
    let mut parents: Vec<_> = (0..512)
        .map(|i| Gc::new(GcCell::new(Some(children[i / 64].clone()))))
        .collect();
    drop(children);
    force_collect();
    assert!(!collect_step(1));
    // The queue now owns both root pages and newly discovered pages.
    force_collect();
    assert_eq!(DONE.get(), 0);
    assert!(!collect_step(1));
    parents[0].set_edge(parents[511].borrow().as_ref());
    for link in &parents[448..] {
        link.set_edge(None);
    }
    parents.truncate(448);
    while !collect_step(1) {}
    assert_eq!(parents[0].borrow().as_deref().unwrap().0, 7);
    force_collect();
    assert_eq!(DONE.get(), 0);
    drop(parents);
    force_collect();
    assert_eq!(DONE.get(), 8);
}
