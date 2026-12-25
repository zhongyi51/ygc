//! Deterministic interleavings at the boundaries of one collector pass.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Incremented,
    Sampled,
    AfterRow(usize),
    Scanned,
    Cut,
    Closed,
}

#[cfg(feature = "derive")]
#[path = "../tests/support/barrier.rs"]
mod barrier;

type Hook = (Phase, Box<dyn FnOnce() + Send>);
static HOOK: parking_lot::Mutex<Option<Hook>> = parking_lot::Mutex::new(None);

pub(crate) fn at(phase: Phase) {
    let mut hook = HOOK.lock();
    if hook.as_ref().is_some_and(|h| h.0 == phase) {
        let (_, invoke) = hook.take().unwrap();
        drop(hook);
        invoke()
    }
}

#[cfg(feature = "derive")]
mod interleavings {
    use super::barrier::Barrier;
    use super::{Phase, HOOK};
    use crate::{configure, force_collect, Config, Gc, GcCell, Schedule, Trace};
    use std::sync::Arc;

    #[derive(Trace)]
    struct Node {
        value: u32,
        edge: GcCell<Option<Gc<Node>>>,
    }

    fn new(value: u32) -> Gc<Node> {
        Gc::new(Node {
            value,
            edge: GcCell::new(None),
        })
    }

    // Run the mutation on a different OS thread while the collector waits.
    fn during<T: Send>(phase: Phase, change: impl FnOnce() -> T + Send) -> (crate::Report, T) {
        let start = Arc::new(Barrier::new(2));
        let done = Arc::new(Barrier::new(2));
        let (a, b) = (start.clone(), done.clone());
        *HOOK.lock() = Some((
            phase,
            Box::new(move || {
                a.wait();
                b.wait();
            }),
        ));
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                start.wait();
                let output = change();
                done.wait();
                output
            });
            (force_collect(), writer.join().unwrap())
        })
    }

    #[test]
    fn moves_clones_and_replacement_crossing_the_cut() {
        configure(Config {
            schedule: Schedule::Manual,
            ..Config::default()
        })
        .unwrap();

        // Before the edge scan an outside root is cloned and moved into
        // a self-cycle. The new count must be sticky even without a write
        // notification, or the unmodified outside handle would be lost.
        let target = new(11);
        // Many completed clones before and after arming must not erase
        // the first copy notice or keep it across subsequent collections.
        if !cfg!(miri) {
            for _ in 0..65536 {
                drop(target.clone());
            }
        }
        let (pass, ()) = during(Phase::Sampled, || {
            target.edge.set_edge(Some(&target));
            if !cfg!(miri) {
                for _ in 0..65535 {
                    drop(target.clone());
                }
            }
        });
        assert_eq!((pass.reclaimed, pass.added, pass.invalidations), (0, 1, 0));
        assert_eq!(target.value, 11);
        drop(target);
        assert_eq!(force_collect().reclaimed, 1);

        // A move does not increment the count. The dirtied edge must
        // restore the target root before the source is destroyed.
        let source = new(21);
        source.edge.replace(Some(new(22)));
        let (pass, root) = during(Phase::Scanned, move || source.edge.take().unwrap());
        assert_eq!(pass.invalidations, 1);
        assert_eq!(root.value, 22);
        assert_eq!(pass.reclaimed, 0); // source was counted at the sample
        drop(root);
        assert_eq!(force_collect().reclaimed, 2);

        // Actual counterexample from the finite model. Reverse the only
        // edge by two pure moves after scanning A but before scanning B.
        // Both samples are 1, both captured incoming counts are 1, and
        // neither copy flag changes. The dirty log alone roots B.
        let a = new(23);
        a.edge.replace(Some(new(24)));
        let (pass, b) = during(Phase::AfterRow(0), move || {
            let b = a.edge.take().unwrap();
            b.edge.replace(Some(a));
            b
        });
        assert_eq!(
            (pass.added, pass.roots, pass.invalidations, pass.edges),
            (0, 1, 1, 2)
        );
        assert_eq!(b.value, 24);
        assert_eq!(b.edge.borrow().as_ref().unwrap().value, 23);
        drop(b);
        assert_eq!(force_collect().reclaimed, 2);

        // A borrow via a live source can escape as a new handle after
        // the cut. Neither side of this edge may be collected early.
        let source = new(31);
        source.edge.replace(Some(new(32)));
        let (pass, root) = during(Phase::Cut, move || source.edge.take().unwrap());
        assert_eq!((pass.reclaimed, pass.invalidations), (0, 0));
        assert_eq!(root.value, 32);
        drop(root);
        assert_eq!(force_collect().reclaimed, 2);

        // Move a watched cell out of its enclosing traced container.
        let nested = Gc::new(GcCell::new(vec![GcCell::new(Some(new(42)))]));
        let (pass, root) = during(Phase::Scanned, move || {
            nested.pop().unwrap().into_inner().unwrap()
        });
        assert!(pass.invalidations >= 1);
        assert_eq!(root.value, 42);
        drop(root);
        assert_eq!(force_collect().reclaimed, 2);

        // Transfer across two scanned cells and remove the last direct
        // user reference. The new path must survive.
        let a = new(51);
        let b = new(52);
        a.edge.replace(Some(new(53)));
        let (pass, ()) = during(Phase::Scanned, || {
            b.edge.replace(a.edge.take());
        });
        assert_eq!(pass.invalidations, 2);
        assert_eq!(b.edge.borrow().as_ref().unwrap().value, 53);
        drop((a, b));
        assert_eq!(force_collect().reclaimed, 3);

        pending_copy();
        closed_cycles();
        simultaneous_domains();
        interleaved_slices();
    }

    // Stop the copier *after* its increment and *before* its notification,
    // for an entire cut and sweep. Only the borrowed source can protect it.
    fn pending_copy() {
        let parent = new(57);
        parent.edge.replace(Some(new(58)));
        let begin = Arc::new(Barrier::new(2));
        let pause = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        let (start, paused, finish) = (begin.clone(), pause.clone(), resume.clone());
        *HOOK.lock() = Some((
            Phase::Sampled,
            Box::new(move || {
                *HOOK.lock() = Some((
                    Phase::Incremented,
                    Box::new(move || {
                        paused.wait();
                        finish.wait();
                    }),
                ));
                start.wait();
                pause.wait();
            }),
        ));
        let (pass, child) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                begin.wait();
                parent.edge.borrow().as_ref().unwrap().clone()
            });
            let pass = force_collect();
            resume.wait();
            (pass, worker.join().unwrap())
        });
        assert_eq!((pass.added, pass.roots, pass.retained), (0, 1, 2));
        drop(parent);
        assert_eq!(force_collect().reclaimed, 1);
        assert_eq!(child.value, 58);
        drop(child);
        assert_eq!(force_collect().reclaimed, 1);
    }

    fn closed_cycles() {
        fn collect(closed: bool, reclaimed: usize) {
            *HOOK.lock() = Some((Phase::Closed, Box::new(|| {})));
            let report = force_collect();
            assert_eq!(HOOK.lock().take().is_none(), closed);
            assert_eq!(report.reclaimed, reclaimed);
        }

        let root = new(61);
        let pair = new(62);
        pair.edge.replace(Some(new(63)));
        pair.edge
            .borrow()
            .as_ref()
            .unwrap()
            .edge
            .set_edge(Some(&pair));
        drop(pair);
        collect(true, 2); // closed dead pair alongside an independent live node

        let child = new(64);
        child.edge.set_edge(Some(&root));
        drop(child);
        collect(false, 1); // target in the same cohort is still live
        drop(root);
        collect(true, 1);
        drop(Gc::new(vec![new(65)]));
        collect(false, 2); // a Vec owns a separate allocation
        drop(Gc::new(crate::OnceLock::from(new(66))));
        collect(false, 2); // a once cell can finish initializing after its scan
    }

    // A bounded version of the two-worker protocol for both Miri borrow
    // models. Both workers retire slots on the same physical page. Neither
    // can reclaim the two cross-cohort endpoints until they rejoin.
    fn simultaneous_domains() {
        use crate::{
            collector::{Collection, Heap},
            pool::Cache,
            Report,
        };
        let mut cache = Cache::default();
        let mut allocate = |value| {
            Gc::allocate(
                Node {
                    value,
                    edge: GcCell::new(None),
                },
                &mut cache,
            )
        };
        let (a, ra) = allocate(1);
        let (b, rb) = allocate(2);
        let (x, rx) = allocate(3);
        let (y, ry) = allocate(4);
        let size = ra.bytes();
        a.edge.set_edge(Some(&b));
        b.edge.set_edge(Some(&a));
        x.edge.set_edge(Some(&x));
        y.edge.set_edge(Some(&y));
        let mut young = Heap::default();
        let mut old = Heap::default();
        young.new.extend([ra, rx]);
        old.new.extend([rb, ry]);
        let mut pass = Report::default();
        old.collect(Collection::Young, 1, 2 * size, &mut pass);
        assert_eq!(pass.retained, 2);
        let cohort = old.detach();
        drop((a, b, x, y));
        let barrier = Barrier::new(2);
        let ready = &barrier;
        let survivors = std::thread::scope(|scope| {
            let job = scope.spawn(move || {
                ready.wait();
                old.old_pass(cohort)
            });
            ready.wait();
            let mut minor = Report::default();
            young.collect(Collection::Young, 1, 2 * size, &mut minor);
            let (survivors, major) = job.join().unwrap();
            assert_eq!((minor.reclaimed, major.reclaimed), (1, 1));
            assert_eq!((minor.edges, major.edges), (1, 1));
            survivors
        });
        young.merge(survivors);
        let mut merged = Report::default();
        young.collect(Collection::Full, 1, 0, &mut merged);
        assert_eq!((merged.reclaimed, merged.edges), (2, 2));
        assert_eq!(young.bytes, 0);
    }

    // Interleave a pure two-move edge reversal and a whole nursery sweep
    // between two adjacent rows of an old-generation snapshot. The final
    // two payloads form an unrelated dead cycle spanning destructor slices.
    fn interleaved_slices() {
        use crate::{
            collector::{Collection, Heap, Slicing},
            pool::Cache,
            Report,
        };
        let mut cache = Cache::default();
        let mut allocate = |value| {
            Gc::allocate(
                Node {
                    value,
                    edge: GcCell::new(None),
                },
                &mut cache,
            )
        };
        let (a, ra) = allocate(1);
        let (b, rb) = allocate(2);
        let (x, rx) = allocate(3);
        let (y, ry) = allocate(4);
        let size = ra.bytes();
        a.edge.replace(Some(b));
        x.edge.set_edge(Some(&y));
        y.edge.set_edge(Some(&x));
        let mut heap = Heap::default();
        heap.new.extend([ra, rb, rx, ry]);
        let mut report = Report::default();
        heap.collect(Collection::Young, 1, size * 4, &mut report);
        assert_eq!(report.retained, 4);
        drop((x, y));
        let mut slices = Slicing::default();
        slices.start(heap.detach());
        for _ in 0..5 {
            assert!(slices.advance(1).is_none())
        }
        let b = a.edge.take().unwrap();
        b.edge.replace(Some(a));
        let (n, rn) = allocate(5);
        n.edge.set_edge(Some(&n));
        drop(n);
        heap.new.push(rn);
        let mut minor = Report::default();
        heap.collect(Collection::Young, 1, size, &mut minor);
        assert_eq!(minor.reclaimed, 1);
        let (survivors, major) = (0..64).find_map(|_| slices.advance(1)).unwrap();
        assert!(!slices.active());
        assert_eq!(
            (major.reclaimed, major.invalidations, major.added),
            (2, 1, 0)
        );
        assert!(major.old_only && major.slices > 16);
        assert_eq!(major.scan + major.mark + major.sweep, major.total);
        assert_eq!(b.value, 2);
        assert_eq!(b.edge.borrow().as_ref().unwrap().value, 1);
        heap.merge(survivors);
        drop(b);
        slices.start(heap.detach());
        let (empty, r) = (0..32).find_map(|_| slices.advance(1)).unwrap();
        assert_eq!(r.reclaimed, 2);
        heap.merge(empty);
        assert_eq!(heap.bytes, 0);
    }
}
