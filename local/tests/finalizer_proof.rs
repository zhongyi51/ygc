//! A page may skip only callbacks that are empty for its complete type.
use std::cell::Cell;
use ygc::{collect_young, force_collect, Finalize, Gc, GcCell, Trace};

thread_local! {
    static CALLBACK: Cell<usize> = const { Cell::new(0) };
    static GLUE: Cell<usize> = const { Cell::new(0) };
}

#[derive(Trace)]
struct Notify(usize);
impl Finalize for Notify {
    fn finalize(&self) {
        CALLBACK.set(CALLBACK.get() + self.0);
    }
}

#[test]
fn value_changing_after_first_allocation_still_finalizes() {
    #[derive(Trace, Finalize)]
    struct Outer {
        inner: GcCell<Vec<Option<Notify>>>,
    }
    let first = Gc::new(Outer {
        inner: GcCell::new(vec![]),
    });
    let next = Gc::new(Outer {
        inner: GcCell::new(vec![Some(Notify(2))]),
    });
    first.inner.borrow_mut().push(Some(Notify(4)));
    drop((first, next));
    collect_young();
    assert_eq!(CALLBACK.get(), 6);
}

#[test]
fn initial_variant_cannot_certify_an_enum() {
    #[derive(Trace, Finalize)]
    enum Choice {
        Empty,
        Value(Notify),
    }
    let first = Gc::new(Choice::Empty);
    drop(Gc::new(Choice::Value(Notify(5))));
    force_collect();
    assert_eq!(CALLBACK.get(), 5);
    drop(first);
}

#[derive(Finalize)]
struct Manual;
unsafe impl Trace for Manual {
    unsafe fn root(&self) {}
    unsafe fn unroot(&self) {}
    unsafe fn trace(&self) {}
    fn finalize_glue(&self) {
        GLUE.set(GLUE.get() + 1);
    }
}

#[test]
fn manual_glue_and_erased_values_are_conservative() {
    #[derive(Trace, Finalize)]
    struct Erased(Box<dyn Trace>);
    drop(Gc::new(Erased(Box::new(4u32))));
    drop(Gc::new(Erased(Box::new(Notify(10)))));
    drop(Gc::new(Manual));
    drop(Gc::new(Erased(Box::new(Manual))));
    force_collect();
    assert_eq!(CALLBACK.get(), 10);
    assert_eq!(GLUE.get(), 2);
}

#[test]
#[cfg(feature = "unstable-stats")]
fn handles_do_not_own_their_targets_callback() {
    #[derive(Trace, Finalize)]
    struct Plain {
        edges: GcCell<Vec<Gc<Notify>>>,
        payload: String,
    }
    let start = ygc::metrics().finalized_objects;
    let plain = Gc::new(Plain {
        edges: GcCell::new(vec![Gc::new(Notify(7))]),
        payload: "freed by Rust drop".to_string(),
    });
    drop(plain);
    force_collect();
    assert_eq!(CALLBACK.get(), 7);
    assert_eq!(ygc::metrics().finalized_objects - start, 1);
}

#[test]
#[cfg(feature = "unstable-stats")]
fn no_callback_does_not_mean_no_destructor() {
    use std::rc::Rc;
    let value: Rc<str> = "last resource".into();
    let before = ygc::metrics().finalized_objects;
    let handle = Gc::new(value.clone());
    force_collect();
    drop(handle);
    assert_eq!(Rc::strong_count(&value), 2);
    while !ygc::collect_step(1) {}
    assert_eq!(Rc::strong_count(&value), 1);
    assert_eq!(ygc::metrics().finalized_objects, before);
}
