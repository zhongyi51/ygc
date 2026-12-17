use ygc::{Finalize, Gc, Trace};

// This impl should *not* require T: Trace.
#[derive(Finalize, Trace)]
struct Thunk<T>(fn() -> T);

struct NotTrace;

#[test]
fn test_derive_bounds() {
    let _: Gc<Thunk<NotTrace>> = Gc::new(Thunk(|| NotTrace));
}

// A field can depend on both T and the type currently being derived.
// The original Gc<T>: Trace where T: Trace creates a cycle here (#186).
#[derive(Finalize, Trace)]
struct Generic<T: 'static> {
    payload: T,
    next: ygc::GcCell<Option<Gc<Generic<T>>>>,
}

#[test]
fn recursive_parameterized_type() {
    let x = Gc::new(Generic {
        payload: 11u32,
        next: ygc::GcCell::new(None),
    });
    *x.next.borrow_mut() = Some(x.clone());
    ygc::force_collect();
    assert_eq!(x.next.borrow().as_ref().unwrap().payload, 11);
}
