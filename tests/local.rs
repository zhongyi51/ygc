#![cfg(not(feature = "concurrent"))]
#[cfg(feature = "derive")]
mod local {
    mod barrier_model;
    mod ergonomics;
    mod generations;
    mod incremental;
    mod nursery;
    mod oracle;
    mod sweep;
}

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

#[test]
fn failed_configuration_keeps_the_previous_policy() {
    use std::panic::catch_unwind;
    use ygc::{collect_young, configure, stats};

    configure(|cfg| {
        cfg.threshold = 4096;
        cfg.incremental = false;
    });
    assert!(catch_unwind(|| {
        configure(|cfg| {
            cfg.threshold = 1;
            cfg.used_space_ratio = f64::NAN;
        });
    })
    .is_err());
    assert!(catch_unwind(|| configure(|cfg| {
        cfg.incremental = true;
        panic!("abort configuration")
    }))
    .is_err());
    configure(|cfg| {
        assert_eq!(cfg.threshold, 4096);
        assert!(!cfg.incremental);
    });
    let before = stats().collections_performed;
    let handle = Gc::new(123);
    collect_young();
    force_collect();
    assert_eq!(*handle, 123);
    assert_eq!(stats().collections_performed, before + 2);
}

#[test]
fn over_aligned_zero_sized_box_moves_one_destructor() {
    thread_local! { static DROPS: Cell<usize> = const { Cell::new(0) }; }
    #[repr(align(256))]
    struct Resource;
    impl Drop for Resource {
        fn drop(&mut self) {
            DROPS.set(DROPS.get() + 1);
        }
    }
    let value: Gc<Leaf<Resource>> = Gc::from(Box::new(Leaf(Resource)));
    let ptr = Gc::into_raw(value);
    assert!(ptr.is_aligned());
    force_collect();
    assert_eq!(DROPS.get(), 0);
    // SAFETY: the outstanding raw root is consumed once, on this thread.
    drop(unsafe { Gc::from_raw(ptr) });
    force_collect();
    assert_eq!(DROPS.get(), 1);
}
