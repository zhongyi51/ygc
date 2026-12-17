//! Adversarial finalization and unwinding. All manipulations of the object
//! graph in finalizers use the safe public interface.
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use ygc::{collect_young, force_collect, Finalize, Gc, GcCell, Trace};

#[derive(Trace, Finalize)]
struct Child {
    data: String,
    grandchild: Gc<u64>,
}

fn child() -> Gc<Child> {
    Gc::new(Child {
        data: String::from("revived"),
        grandchild: Gc::new(123),
    })
}

thread_local! {
    static SAVED: RefCell<Option<Gc<Child>>> = const { RefCell::new(None) };
}

#[derive(Trace)]
struct Save(Gc<Child>);

impl Finalize for Save {
    fn finalize(&self) {
        SAVED.with(|s| *s.borrow_mut() = Some(self.0.clone()));
    }
}

// Upstream #124. The second mark must survive until reclamation.
#[test]
fn root_created_by_finalizer_retains_the_whole_subgraph() {
    for collect in [force_collect, collect_young] {
        drop(Gc::new(Save(child())));
        collect();
        let saved = SAVED.with(|s| s.take().unwrap());
        assert_eq!(saved.data, "revived");
        assert_eq!(*saved.grandchild, 123);
        force_collect();
        assert_eq!(*saved.grandchild, 123);
        drop(saved);
        force_collect();
        #[cfg(feature = "unstable-stats")]
        assert_eq!(ygc::metrics().live_objects, 0);
    }
}

#[derive(Trace)]
struct Link {
    owner: Gc<GcCell<Vec<Gc<Child>>>>,
    child: Gc<Child>,
}
impl Finalize for Link {
    fn finalize(&self) {
        self.owner.push(self.child.clone());
    }
}

#[test]
fn finalizer_writes_to_an_old_source_before_minor_sweep() {
    let live = Gc::new(GcCell::new(Vec::new()));
    force_collect();
    drop(Gc::new(Link {
        owner: live.clone(),
        child: child(),
    }));
    collect_young();
    assert_eq!(*live.borrow()[0].grandchild, 123);
    force_collect();
    assert_eq!(live.borrow()[0].data, "revived");
}

thread_local! {
    static OWNER: RefCell<Option<Gc<FormerRoot>>> = const { RefCell::new(None) };
    static CHECKED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Trace)]
struct FormerRoot(GcCell<Option<Gc<Child>>>);
impl Finalize for FormerRoot {
    fn finalize(&self) {
        assert_eq!(*self.0.borrow().as_ref().unwrap().grandchild, 123);
        CHECKED.set(true);
    }
}

#[derive(Trace)]
struct Transfer(Gc<Child>);
impl Finalize for Transfer {
    fn finalize(&self) {
        let owner = OWNER.with(|s| s.take().unwrap());
        *owner.0.borrow_mut() = Some(self.0.clone());
        // Ownership of the original live object ends during finalization.
        drop(owner);
    }
}

#[test]
fn lost_root_still_keeps_its_new_dependencies_until_next_finalization() {
    OWNER.with(|s| *s.borrow_mut() = Some(Gc::new(FormerRoot(GcCell::new(None)))));
    drop(Gc::new(Transfer(child())));
    force_collect();
    assert!(!CHECKED.get());
    force_collect();
    assert!(CHECKED.get());
}

thread_local! {
    static FAIL: Cell<bool> = const { Cell::new(true) };
    static DROPS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Trace)]
struct Panicky(Gc<Child>);
impl Finalize for Panicky {
    fn finalize(&self) {
        if FAIL.replace(false) {
            panic!("finalizer");
        }
        assert_eq!(self.0.data, "revived");
    }
}

#[test]
fn panic_in_finalization_discards_partial_marks() {
    let keeper = child();
    drop(Gc::new(Panicky(child())));
    assert!(catch_unwind(force_collect).is_err());
    collect_young();
    assert_eq!(keeper.data, "revived");
    drop(keeper);
    force_collect();
    #[cfg(feature = "unstable-stats")]
    assert_eq!(ygc::metrics().live_objects, 0);
}

struct PanickyDrop;
impl Finalize for PanickyDrop {}
unsafe impl Trace for PanickyDrop {
    ygc::unsafe_empty_trace!();
}
impl Drop for PanickyDrop {
    fn drop(&mut self) {
        DROPS.set(DROPS.get() + 1);
        if FAIL.replace(false) {
            panic!("drop");
        }
    }
}

#[test]
fn panic_in_drop_completes_the_dead_set_and_restores_the_collector() {
    for _ in 0..3 {
        drop(Gc::new(PanickyDrop));
    }
    assert!(catch_unwind(collect_young).is_err());
    assert!(ygc::finalizer_safe());
    assert_eq!(DROPS.get(), 3);
    drop(Gc::new(PanickyDrop));
    force_collect();
    assert_eq!(DROPS.get(), 4);
}

struct FailingTrace(Gc<Child>);
impl Finalize for FailingTrace {}
unsafe impl Trace for FailingTrace {
    unsafe fn trace(&self) {
        self.0.trace();
        if FAIL.replace(false) {
            panic!("trace");
        }
    }
    unsafe fn root(&self) {
        self.0.root()
    }
    unsafe fn unroot(&self) {
        self.0.unroot()
    }
    fn finalize_glue(&self) {}
}

#[test]
fn panic_in_mark_does_not_reuse_a_stale_work_stack() {
    let live = Gc::new(FailingTrace(child()));
    assert!(catch_unwind(force_collect).is_err());
    collect_young();
    assert_eq!(*live.0.grandchild, 123);
}

#[derive(Trace)]
struct Reenter;
impl Finalize for Reenter {
    fn finalize(&self) {
        assert!(catch_unwind(force_collect).is_err());
        assert!(catch_unwind(|| Gc::new(1)).is_err());
    }
}

#[test]
fn recursive_collections_fail_before_allocation() {
    drop(Gc::new(Reenter));
    force_collect();
    assert_eq!(*Gc::new(2), 2);
}

#[derive(Trace)]
struct BackEdge(Gc<Container>);
#[derive(Trace, Finalize)]
struct Container(GcCell<Option<BackEdge>>);
impl Finalize for BackEdge {
    fn finalize(&self) {
        // A raw &T without a guard here could be invalidated by following
        // the back edge. This must see the active shared borrow.
        assert!(self.0 .0.try_borrow_mut().is_err());
        CHECKED.set(true);
    }
}

#[test]
fn field_finalizer_cannot_invalidate_its_own_reference() {
    let a = Gc::new(Container(GcCell::new(None)));
    *a.0.borrow_mut() = Some(BackEdge(a.clone()));
    drop(a);
    force_collect();
    assert!(CHECKED.get());
}

#[test]
fn active_mutation_can_survive_a_caught_unwind() {
    let owner = Gc::new(GcCell::new(None));
    force_collect();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut dst = owner.borrow_mut();
        *dst = Some(child());
        collect_young();
        panic!("user callback");
    }));
    force_collect();
    assert_eq!(owner.borrow().as_ref().unwrap().data, "revived");
}

#[derive(Trace)]
struct RestoreBorrowed {
    target: Gc<Child>,
    sink: Gc<GcCell<Option<Gc<Child>>>>,
}

impl Finalize for RestoreBorrowed {
    fn finalize(&self) {
        // This path makes no external root. The write barrier alone
        // must request a remark, even for old-to-old transfers.
        self.sink.set_edge(Some(&self.target));
    }
}

#[test]
fn direct_borrowed_write_remarks_after_resurrection() {
    for (promote, collect) in [(true, force_collect as fn()), (false, collect_young)] {
        let sink = Gc::new(GcCell::new(None));
        force_collect();
        let restore = Gc::new(RestoreBorrowed {
            target: child(),
            sink: sink.clone(),
        });
        if promote {
            force_collect();
        }
        drop(restore);
        collect();
        assert_eq!(*sink.borrow().as_ref().unwrap().grandchild, 123);
        drop(sink);
        force_collect();
    }
}
