use std::collections::HashSet;
use ygc_shared::*;

#[test]
fn partially_live_pages_reuse_holes_and_release_high_water() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let pages = if cfg!(miri) { 2 } else { 400 };
    let mut live = Vec::new();
    let mut addresses = HashSet::new();
    for i in 0..64 * pages {
        let value = Gc::new(i as u64);
        assert!(addresses.insert(Gc::as_ptr(&value)));
        if i % 64 == 17 {
            live.push(value);
        }
    }
    let pass = force_collect();
    assert_eq!(pass.retained, pages);
    assert_eq!(stats().pages_created, pages);
    // Use a different record type in the same size class.
    let holes: Vec<_> = (0..63 * pages).map(|i| Gc::new([i as u8; 12])).collect();
    assert_eq!(stats().pages_created, pages);
    for (i, item) in live.iter().enumerate() {
        assert_eq!(**item, (i * 64 + 17) as u64);
    }
    for (i, item) in holes.iter().enumerate() {
        assert_eq!(**item, [i as u8; 12]);
    }
    assert_eq!(force_collect().retained, 64 * pages);
    drop(holes);
    assert_eq!(force_collect().retained, pages);
    drop(live);
    assert_eq!(force_collect().reclaimed, pages);
    assert!(stats().pool_reserved_bytes <= 8 * (64 + 32 * 64));
    // Dedicated large records, alignment padding and weakly aligned data.
    let large = Gc::new([42u8; 4096]);
    let array = Gc::new([7u128; 7]);
    assert_eq!(Gc::as_ptr(&array).addr() % 16, 0);
    assert_eq!(force_collect().retained, 2);
    assert_eq!(large[4000], 42);
    drop((large, array));
    assert_eq!(force_collect().reclaimed, 2);
}
