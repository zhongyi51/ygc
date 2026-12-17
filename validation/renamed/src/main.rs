#![deny(warnings)]
use gc::{Finalize, Gc, GcCell, Trace};

#[derive(Trace, Finalize)]
struct Client(GcCell<Option<Gc<Client>>>);

fn main() {
    let node = Gc::new(Client(GcCell::new(None)));
    *node.0.borrow_mut() = Some(node.clone());
    gc::force_collect();
    assert!(Gc::ptr_eq(&node, node.0.borrow().as_ref().unwrap()));
    drop(node);
    gc::force_collect();
}
