use std::cell::Cell;
use ygc::{collect_young, force_collect, Gc, GcCell, Trace};

#[derive(Trace)]
struct Record {
    touches: Cell<u32>,
    next: GcCell<Option<Gc<Record>>>,
}

fn increment(r: &Record) {
    r.touches.set(r.touches.get() + 1);
}

#[test]
fn borrowed_parameters_and_moving_ownership() {
    let head = Gc::new(Record {
        touches: Cell::new(0),
        next: GcCell::default(),
    });
    force_collect();
    let tail = Gc::new(Record {
        touches: Cell::new(0),
        next: GcCell::new(Some(head.clone())),
    });
    assert!(head.next.replace(Some(tail)).is_none());
    collect_young();
    increment(head.next.borrow().as_deref().unwrap());
    let detached = head.next.take().unwrap();
    drop(head);
    force_collect();
    assert_eq!(detached.touches.get(), 1);
    assert!(detached
        .next
        .borrow()
        .as_ref()
        .unwrap()
        .next
        .borrow()
        .is_none());
}

#[test]
fn detached_sendable_cell_can_change_threads() {
    let owner = Gc::new(GcCell::new(Some(GcCell::new(32u32))));
    collect_young();
    let cell = owner.take().unwrap();
    drop(owner);
    force_collect();
    std::thread::spawn(move || {
        cell.replace(11);
        assert_eq!(cell.into_inner(), 11);
    })
    .join()
    .unwrap();
}

#[test]
fn static_leaf_is_not_managed() {
    static TEXT: &str = "borrow me";
    let s = Gc::new(TEXT);
    let borrowed: &str = &s;
    force_collect();
    assert!(std::ptr::eq(borrowed, TEXT));
}
