use ygc_shared::*;

#[test]
fn projections_keep_exactly_one_lock_and_one_barrier() {
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let c = Gc::new(GcCell::new((
        vec![Gc::new(7u32), Gc::new(11u32)],
        "sample".to_owned(),
    )));
    let view = c.borrow();
    let via = GcCellRef::clone(&view);
    let (ints, text) = GcCellRef::map_split(view, |x| (&x.0[..], x.1.as_str()));
    let (first, rest) = GcCellRef::map_split(ints, |x| x.split_first().unwrap());
    let first = GcCellRef::map(first, |g| &**g);
    assert_eq!(*first, 7);
    let last = GcCellRef::filter_map(rest, |s| s.get(2)).unwrap_err();
    let last = GcCellRef::filter_map(last, |s| s.first()).unwrap();
    drop(via);
    let mut views = Vec::new();
    for _ in 0..8 {
        views.push(GcCellRef::clone(&text));
    }
    drop(text);
    assert_eq!(format!("{} {:?}", views[2], views[2]), "sample \"sample\"");
    assert_eq!(force_collect().edges, 2);
    assert!(c.try_borrow_mut().is_err());
    assert_eq!(**last, 11);
    drop((first, last));
    assert!(c.try_borrow_mut().is_err());
    drop(views);
    let w = c.borrow_mut();
    let w = GcCellRefMut::map(w, |t| &mut t.0[..]);
    let w = GcCellRefMut::filter_map(w, |s| s.get_mut(4)).unwrap_err();
    let mut w = GcCellRefMut::filter_map(w, |s| s.first_mut()).unwrap();
    assert!(c.try_borrow().is_err());
    let old = std::mem::replace(&mut *w, Gc::new(13));
    let pass = force_collect();
    assert_eq!((pass.busy, pass.reclaimed), (1, 0));
    assert_eq!(format!("{} {:?}", w, w), "13 13");
    assert_eq!(*old, 7);
    drop((w, old));
    assert_eq!(force_collect().reclaimed, 1);
    let old = GcCellRef::map(c.borrow(), |v| &v.0[0]).clone();
    assert_eq!(*old, 13);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = GcCellRefMut::map::<u32>(c.borrow_mut(), |_| panic!("mapping panic"));
    }))
    .is_err());
    assert!(c.try_borrow_mut().is_ok());
    drop((c, old));
    assert_eq!(force_collect().reclaimed, 3);

    let mut linear = GcCell::new([1, 2, 3]);
    let slice: &mut GcCell<[u32]> = &mut linear;
    slice.get_mut()[0] = 4;
    assert_eq!(slice.borrow()[0], 4);
    assert_eq!(linear.into_inner(), [4, 2, 3]);
}
