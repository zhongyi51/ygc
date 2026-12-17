#![cfg(feature = "derive")]
use std::sync::{Arc, Barrier, OnceLock};
use ygc_shared::*;

#[derive(Trace)]
struct Node {
    edge: OnceLock<Gc<Node>>,
    id: u32,
}

#[test]
fn a_running_once_initializer_cannot_block_the_marker_or_lose_its_handle() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let node = |id| {
        Gc::new(Node {
            edge: OnceLock::new(),
            id,
        })
    };
    let a = node(1);
    let b = node(2);
    let start = Arc::new(Barrier::new(2));
    let done = Arc::new(Barrier::new(2));
    let (s, d) = (start.clone(), done.clone());
    let writer = a.clone();
    b.edge.set(a.clone()).ok().unwrap();
    let join = std::thread::spawn(move || {
        writer.edge.get_or_init(|| {
            s.wait();
            d.wait();
            b
        });
    });
    start.wait();
    assert!(a.edge.get().is_none());
    assert_eq!(force_collect().retained, 2);
    done.wait();
    join.join().unwrap();
    assert_eq!(a.edge.get().unwrap().id, 2);
    assert_eq!(force_collect().edges, 2);
    drop(a);
    assert_eq!(force_collect().reclaimed, 2);
}
