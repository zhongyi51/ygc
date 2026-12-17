//! Deterministic interleavings at the boundaries of one collector pass.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Sampled,
    Scanned,
    Cut,
}

type Hook = (Phase, Box<dyn FnOnce() + Send>);
static HOOK: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);

pub(crate) fn at(phase: Phase) {
    let mut hook = HOOK.lock().unwrap();
    if hook.as_ref().is_some_and(|h| h.0 == phase) {
        let (_, invoke) = hook.take().unwrap();
        drop(hook);
        invoke()
    }
}

#[cfg(feature = "derive")]
mod interleavings {
    use super::{Phase, HOOK};
    use crate::{configure, force_collect, Config, Gc, GcCell, Schedule, Trace};
    use std::sync::{Arc, Barrier};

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
        *HOOK.lock().unwrap() = Some((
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
        // Exercise stamp saturation, reset on sample, and re-saturation
        // during the scan. A wrapping counter could lose the only root.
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
    }
}
