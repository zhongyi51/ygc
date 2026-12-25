#![cfg(feature = "derive")]
use std::sync::Arc;
#[path = "support/barrier.rs"]
mod barrier;
use barrier::Barrier;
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

#[test]
fn initialization_can_retry_and_has_exactly_one_winner() {
    let cell = OnceLock::new();
    let retry = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cell.get_or_init(|| panic!("no value"));
    }));
    assert!(retry.is_err());
    assert!(cell.get().is_none());
    let mut wins = 0;
    std::thread::scope(|s| {
        let c = &cell;
        let writers: Vec<_> = (0..4).map(|n| s.spawn(move || (n, c.set(n)))).collect();
        for writer in writers {
            let (n, outcome) = writer.join().unwrap();
            if let Err(input) = outcome {
                assert_eq!(input, n);
            } else {
                assert_eq!(cell.get(), Some(&n));
                wins += 1;
            }
        }
    });
    assert_eq!(wins, 1);
    let mut cell = cell;
    *cell.get_mut().unwrap() = 42;
    assert_eq!(cell.into_inner(), Some(42));
}
