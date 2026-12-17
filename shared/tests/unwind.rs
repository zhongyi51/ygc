//! This deliberately triggers the standard HashMap destructor's unwind
//! leak. Run it natively; do not disable leak checking for the main suite.
#![cfg(not(miri))]
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use ygc_shared::*;

struct Raise;
static FIRST: AtomicBool = AtomicBool::new(true);
impl Drop for Raise {
    fn drop(&mut self) {
        if FIRST.swap(false, SeqCst) {
            panic!("one controlled resource panic");
        }
    }
}
#[test]
fn panicking_map_element_must_not_abort_the_process_or_recycle_orphans() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let mut map = std::collections::HashMap::new();
    for i in 0..8 {
        map.insert(i, (Leaf(Raise), Gc::new(i)));
    }
    drop(Gc::new(map));
    let rep = force_collect();
    assert_eq!(rep.drop_panics, 1);
    // A future std may finish all remaining drops.
    assert_eq!(rep.reclaimed + rep.quarantined, 9);
    assert_eq!(rep.retained, 0);
    let s = stats();
    assert_eq!(s.quarantined, rep.quarantined as u64);
    assert_eq!(s.live, 0);
    assert_eq!(s.allocated_bytes, s.reclaimed_bytes + s.quarantined_bytes);
    for i in 0..1000 {
        drop(Gc::new(i));
    }
    assert_eq!(force_collect().reclaimed, 1000);
    assert_eq!(stats().quarantined, s.quarantined);
    eprintln!(
        "quarantined {} orphaned slots after one panic",
        s.quarantined
    );
}
