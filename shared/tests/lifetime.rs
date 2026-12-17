#![cfg(feature = "derive")]
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use ygc_shared::*;

#[derive(Trace)]
#[trace(leaf)]
struct Count(Arc<AtomicUsize>);
impl Drop for Count {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[derive(Trace)]
struct Node {
    id: usize,
    edges: GcCell<Vec<Gc<Node>>>,
    _count: Count,
}

fn node(id: usize, count: &Arc<AtomicUsize>) -> Gc<Node> {
    Gc::new(Node {
        id,
        edges: GcCell::default(),
        _count: Count(count.clone()),
    })
}

#[derive(Trace)]
enum Tree<T: 'static> {
    Tip(T),
    Branch {
        left: Gc<Tree<T>>,
        right: Gc<Tree<T>>,
    },
    Empty,
}

#[derive(Trace)]
#[repr(align(256))]
struct Aligned(u64);

#[test]
fn lifetime_and_rust_drop() {
    assert!(configure(Config {
        nursery_bytes: 0,
        ..Config::default()
    })
    .is_err());
    configure(Config {
        schedule: Schedule::Manual,
        history: 3,
        ..Config::default()
    })
    .unwrap();
    assert!(configure(Config::default()).is_err());
    assert_eq!(
        std::mem::size_of::<Gc<Node>>(),
        std::mem::size_of::<usize>()
    );
    assert_eq!(
        std::mem::size_of::<Option<Gc<Node>>>(),
        std::mem::size_of::<usize>()
    );
    fn thread_safe<T: Send + Sync + 'static>() {}
    thread_safe::<Gc<Node>>();
    thread_safe::<GcCell<Vec<Gc<Node>>>>();

    let count = Arc::new(AtomicUsize::new(0));
    let a = node(1, &count);
    a.edges.push_ref(&a);
    a.edges.push_ref(&a);
    assert_eq!(collect_young().retained, 1);

    let b = node(2, &count);
    b.edges.push_ref(&a);
    a.edges.push(b);
    let pass = collect_young();
    assert_eq!((pass.retained, pass.examined, pass.edges), (1, 1, 0));
    assert_eq!(a.edges.borrow()[2].id, 2);
    // A busy cell does not block a scan even when the writer is this thread.
    let mut guard = a.edges.borrow_mut();
    let p = force_collect();
    assert_eq!((p.busy, p.retained), (1, 2));
    assert!(a.edges.try_borrow().is_err());
    guard.swap(0, 2);
    drop(guard);
    let raw = Gc::into_raw(a);
    let p = force_collect();
    assert_eq!((p.roots, p.edges, p.reclaimed), (1, 4, 0));
    let restored = unsafe { Gc::from_raw(raw) };
    assert_eq!(restored.edges.borrow()[0].id, 2);
    drop(restored);
    assert_eq!(collect_young().reclaimed, 0);
    assert_eq!(count.load(SeqCst), 0);
    assert_eq!(force_collect().reclaimed, 2);
    assert_eq!(count.load(SeqCst), 2);

    let leaf = Gc::new(Tree::Tip(19u64));
    let tree = Gc::new(Tree::Branch {
        left: leaf.clone(),
        right: leaf,
    });
    let empty = Gc::new(Tree::<u64>::Empty);
    assert_eq!(force_collect().retained, 3);
    match &*tree {
        Tree::Branch { left, right } => assert!(Gc::ptr_eq(left, right)),
        _ => unreachable!(),
    }
    drop((empty, tree));
    assert_eq!(force_collect().reclaimed, 3);

    let aligned = Gc::new(Aligned(17));
    let raw = Gc::into_raw(aligned);
    assert_eq!(raw.addr() % 256, 0);
    let rooted = unsafe { Gc::from_raw(raw) };
    assert_eq!(rooted.0, 17);
    let zst = Gc::new(());
    let zst2 = Gc::new(());
    assert!(!Gc::ptr_eq(&zst, &zst2));
    let zst = unsafe { Gc::from_raw(Gc::into_raw(zst)) };
    assert_eq!(force_collect().retained, 3);
    drop((rooted, zst, zst2));
    assert_eq!(force_collect().reclaimed, 3);

    // A hidden edge is conservatively external, even when it points at
    // another member of the same cohort. It is released by ordinary drop.
    let hidden = Gc::new(Leaf(node(3, &count)));
    drop(hidden);
    assert_eq!(force_collect().reclaimed, 1);
    assert_eq!(count.load(SeqCst), 2);
    assert_eq!(force_collect().reclaimed, 1);
    assert_eq!(count.load(SeqCst), 3);

    // Standard library aggregates, repeated handles and nested cells.
    let mut map = std::collections::BTreeMap::new();
    let n = node(4, &count);
    map.insert(2, Box::new([Ok::<_, Gc<Node>>(n.clone()), Err(n)]));
    drop(Gc::new(map));
    assert_eq!(force_collect().reclaimed, 2);

    // Poison recovery does not skip any edge.
    let cell = Gc::new(GcCell::new(None));
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = cell.borrow_mut();
        *guard = Some(node(5, &count));
        panic!("user panic while writing");
    }))
    .is_err());
    assert_eq!(force_collect().retained, 2);
    assert_eq!(cell.borrow().as_ref().unwrap().id, 5);
    drop(cell);
    assert_eq!(force_collect().reclaimed, 2);

    struct Panic;
    impl Drop for Panic {
        fn drop(&mut self) {
            panic!("ordinary resource destructor")
        }
    }
    let n = node(6, &count);
    n.edges.push_ref(&n);
    drop(Gc::new((Leaf(Panic), n)));
    let p = force_collect();
    assert_eq!((p.drop_panics, p.reclaimed), (1, 2));
    assert_eq!(count.load(SeqCst), 6);

    struct Allocate;
    impl Drop for Allocate {
        fn drop(&mut self) {
            drop(Gc::new(0u64));
            let _ = stats();
            force_collect(); // rejected, caught, counted
        }
    }
    drop(Gc::new(Leaf(Allocate)));
    assert_eq!(force_collect().drop_panics, 1);
    assert_eq!(force_collect().reclaimed, 1);
    let s = stats();
    assert_eq!(s.live, 0);
    assert_eq!(s.drop_panics, 2);
    assert_eq!(s.allocated, s.reclaimed);
    assert_eq!(s.allocated_bytes, s.reclaimed_bytes);
    assert_eq!(history().len(), 3);
}
