//! Exercise the two whole-cohort shortcuts across publication block boundaries.
use ygc_shared::*;

#[test]
fn whole_cohorts_preserve_roots_and_byte_accounting() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let old = Gc::new(41u64);
    let before = collect_young();
    assert_eq!((before.new_objects, before.retained), (1, 1));

    // A rooted old object stays outside each wholly dead nursery.
    for n in [127, 128, 129] {
        for i in 0..n {
            drop(Gc::new((Gc::new(i as u32), old.clone())));
        }
        let dead = collect_young();
        assert_eq!((dead.roots, dead.edges, dead.reclaimed), (0, n, n * 2));
        assert_eq!(dead.reclaimed_bytes, dead.new_bytes);
        assert_eq!(stats().live_bytes, before.new_bytes);
        assert_eq!(collect_young().examined, 0);
    }

    // Every vertex has an external root, including a pair with internal edges.
    let node = Gc::new(GcCell::new(Some(old.clone())));
    let all = force_collect();
    assert_eq!((all.roots, all.edges, all.retained), (2, 1, 2));
    let bytes = stats().live_bytes;
    drop(old);
    let one = force_collect();
    assert_eq!((one.roots, one.retained), (1, 2));
    assert_eq!(**node.borrow().as_ref().unwrap(), 41);
    drop(node);
    let dead = force_collect();
    assert_eq!(
        (dead.roots, dead.reclaimed, dead.reclaimed_bytes),
        (0, 2, bytes)
    );
    let s = stats();
    assert_eq!((s.live, s.live_bytes, s.pending_bytes), (0, 0, 0));
    assert_eq!(s.allocated_bytes, s.reclaimed_bytes);
}
