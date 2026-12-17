#![cfg(not(feature = "concurrent"))]
use std::cell::Cell;
use std::rc::Rc;
use ygc::{collect_step, force_collect, Gc, GcCell, Leaf};

#[test]
fn thread_affine_resources_and_incremental_steps() {
    let value = Rc::new(Cell::new(0u32));
    let managed = Gc::new(Leaf(value.clone()));
    let edges = Gc::new(GcCell::default());
    edges.push_ref(&managed);
    for _ in 0..128 {
        edges.push(Gc::new(Leaf(Rc::new(Cell::new(42)))));
    }
    drop(managed);
    while !collect_step(1) {}
    edges.borrow()[0].set(13);
    assert_eq!(value.get(), 13);
    assert_eq!(Rc::strong_count(&value), 2);
    drop(edges);
    force_collect();
    assert_eq!(Rc::strong_count(&value), 1);
}

#[cfg(not(miri))]
#[tokio::test(flavor = "current_thread")]
async fn local_set_keeps_roots_across_yield() {
    let tasks = tokio::task::LocalSet::new();
    let value = Gc::new(Leaf(Rc::new(String::from("task"))));
    let answer = tasks.spawn_local(async move {
        let text: &str = &value.0;
        tokio::task::yield_now().await;
        force_collect();
        text.len()
    });
    assert_eq!(tasks.run_until(answer).await.unwrap(), 4);
    force_collect();
}

#[cfg(feature = "derive")]
#[test]
fn non_send_and_non_sync_fields_survive_collection() {
    use std::cell::RefCell;
    use ygc::Trace;

    #[derive(Trace)]
    struct LocalState {
        name: Rc<str>,
        calls: Cell<usize>,
        history: Rc<RefCell<Vec<String>>>,
        parent: GcCell<Option<Gc<LocalState>>>,
    }

    let history = Rc::new(RefCell::new(Vec::new()));
    let state = Gc::new(LocalState {
        name: Rc::from("local"),
        calls: Cell::new(0),
        history: history.clone(),
        parent: GcCell::default(),
    });
    state.parent.set_edge(Some(&state));
    // The collector must never try to borrow the user's RefCell.
    let mut log = state.history.borrow_mut();
    log.push(state.name.to_string());
    state.calls.set(state.calls.get() + 1);
    force_collect();
    assert_eq!(state.calls.get(), 1);
    drop(log);
    drop(state);
    force_collect();
    assert_eq!(Rc::strong_count(&history), 1);
    assert_eq!(&*history.borrow(), &["local"]);
}

#[cfg(feature = "derive")]
#[test]
fn empty_containers_still_own_their_hasher() {
    use std::collections::{HashMap, HashSet};
    use ygc::Trace;

    #[derive(Trace)]
    struct Owner {
        map: GcCell<HashMap<u32, u32, Option<Gc<Owner>>>>,
        set: GcCell<HashSet<u32, Option<Gc<Owner>>>>,
        witness: Rc<str>,
    }

    let witness: Rc<str> = Rc::from("owned");
    let owner = Gc::new(Owner {
        map: GcCell::default(),
        set: GcCell::default(),
        witness: witness.clone(),
    });
    owner.map.replace(HashMap::with_hasher(Some(owner.clone())));
    owner.set.replace(HashSet::with_hasher(Some(owner.clone())));
    drop(owner);
    force_collect();
    assert_eq!(Rc::strong_count(&witness), 1);
}
