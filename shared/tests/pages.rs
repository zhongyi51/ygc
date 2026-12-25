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
    reuse_one_burst();
    // Dedicated large records, alignment padding and weakly aligned data.
    let large = Gc::new([42u8; 4096]);
    let array = Gc::new([7u128; 7]);
    assert_eq!(Gc::as_ptr(&array).addr() % 16, 0);
    assert_eq!(force_collect().retained, 2);
    assert_eq!(large[4000], 42);
    drop((large, array));
    assert_eq!(force_collect().reclaimed, 2);
}

// Run in the same test so no other test can touch the process-global pool.
fn reuse_one_burst() {
    const SLOTS: usize = 64;
    // Under Miri use enough pages to exercise partial reuse and an
    // explicit trim. Native builds additionally overflow the hot cache.
    let (cached, surplus) = if cfg!(miri) { (8, 0) } else { (128, 19) };
    const PAGE_BYTES: usize = 32 + 32 * SLOTS;
    let survivor = Gc::new(41u64);
    let mut first = HashSet::new();
    for i in 1..SLOTS * (1 + cached + surplus) {
        let item = Gc::new(i as u64);
        if i < SLOTS {
            first.insert(Gc::as_ptr(&item).addr());
        }
    }
    assert_eq!(collect_young().retained, 1);
    let warm = stats();
    assert_eq!(warm.pool_reserved_bytes, (1 + cached) * PAGE_BYTES);
    // Fill holes in the live page before touching any complete page.
    for i in 1..SLOTS {
        let item = Gc::new(i as u64);
        assert!(first.remove(&Gc::as_ptr(&item).addr()));
    }
    for i in 0..SLOTS * cached {
        drop(Gc::new(i as u64));
    }
    assert_eq!(stats().pages_created, warm.pages_created);
    assert_eq!(*survivor, 41);
    drop(survivor);
    assert_eq!(force_collect().reclaimed, SLOTS * (1 + cached));
    assert!(stats().pool_reserved_bytes <= 8 * PAGE_BYTES);
}
