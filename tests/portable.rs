//! These tests run unchanged against both heaps.
use ygc::{collect_young, force_collect, Gc, GcCell, GcCellRef, GcCellRefMut, Leaf};

#[test]
fn common_api_works_without_macros() {
    let _: fn() = force_collect;
    let _: fn() = collect_young;
    assert_eq!(ygc::CONCURRENT, cfg!(feature = "concurrent"));
    assert_eq!(size_of::<Gc<usize>>(), size_of::<usize>());
    // TLS uses a Cell for the root tag and cannot exploit the null niche.
    #[cfg(feature = "concurrent")]
    assert_eq!(size_of::<Option<Gc<usize>>>(), size_of::<usize>());

    let first = Gc::new(21u32);
    let second = Gc::new(42u32);
    let list = Gc::new(GcCell::new(vec![first.clone()]));
    collect_young();
    list.push_ref(&second);
    list.swap_indices(0, 1);
    let previous = list.replace_at(0, first.clone());
    assert!(Gc::ptr_eq(&previous, &second));
    list.set_edge(1, &second);
    let (a, b) = GcCellRef::map_split(list.borrow(), |v| (&v[0], &v[1]));
    force_collect();
    assert_eq!((**a, **b), (21, 42));
    assert!(list.try_borrow_mut().is_err());
    drop((a, b));
    {
        let mut target = GcCellRefMut::map(list.borrow_mut(), |v| &mut v[0]);
        *target = Gc::new(99);
        assert!(list.try_borrow().is_err());
        force_collect();
        assert_eq!(**target, 99);
    }
    drop((first, second, previous));
    let root = Gc::into_raw(list);
    force_collect();
    // SAFETY: paired with exactly one into_raw on this thread.
    let list = unsafe { Gc::from_raw(root) };
    assert_eq!(*list.pop().unwrap(), 42);
    assert_eq!(*list.take()[0], 99);
    drop(list);
    force_collect();
}

#[test]
fn opaque_references_stay_roots() {
    let leaf = Gc::new(Leaf(Gc::new(7u8)));
    force_collect();
    assert_eq!(*leaf.0, 7);
    drop(leaf);
    // The opaque resource can release its external root only at Drop.
    force_collect();
    force_collect();
}

#[cfg(feature = "derive")]
mod derive {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Arc;
    use ygc::Trace;

    #[derive(Trace)]
    #[trace(leaf)]
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_add(1, SeqCst);
        }
    }

    #[derive(Trace)]
    enum Edge<T: 'static> {
        End,
        One(Gc<T>),
        Two { pair: Box<[Gc<T>; 2]> },
    }

    #[derive(Trace)]
    struct Node {
        id: u32,
        edge: GcCell<Edge<Node>>,
        _counter: Count,
    }

    #[test]
    fn cycle_rooted_while_a_temporary_borrow_is_live() {
        let drops = Arc::new(AtomicUsize::new(0));
        let make = |id| {
            Gc::new(Node {
                id,
                edge: GcCell::new(Edge::End),
                _counter: Count(drops.clone()),
            })
        };
        let a = make(3);
        collect_young();
        let b = make(4);
        b.edge.replace(Edge::One(a.clone()));
        a.edge.replace(Edge::Two {
            pair: Box::new([b.clone(), b]),
        });
        collect_young();
        {
            let guard = a.edge.borrow();
            let Edge::Two { pair } = &*guard else {
                unreachable!()
            };
            let child: &Node = &pair[0];
            force_collect();
            assert_eq!(child.id, 4);
            assert!(Gc::ptr_eq(&pair[0], &pair[1]));
            assert!(matches!(&*child.edge.borrow(), Edge::One(p) if Gc::ptr_eq(p, &a)));
            assert_eq!(drops.load(SeqCst), 0);
        }
        drop(a);
        force_collect();
        assert_eq!(drops.load(SeqCst), 2);
    }
}
