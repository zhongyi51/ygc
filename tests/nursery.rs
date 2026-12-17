//! Promote cohorts without ever losing an incoming edge or a borrow.
#![cfg(all(feature = "unstable-config", feature = "unstable-stats"))]
use std::cell::Cell;
use ygc::{
    collect_young, configure, force_collect, metrics, set_nursery_policy, stats, Finalize, Gc,
    GcCell, NurseryPolicy, Trace,
};

const WINDOW: usize = 16;

type Host = Gc<GcCell<Vec<Gc<u64>>>>;

fn prepare(mode: NurseryPolicy) -> (Gc<[u8; 8192]>, Host) {
    let table = Gc::new([5; 8192]);
    let host = Gc::new(GcCell::new(vec![]));
    let before = stats().bytes_allocated;
    drop(Gc::new(0u64));
    let stride = stats().bytes_allocated - before;
    force_collect();
    set_nursery_policy(mode);
    configure(|c| c.threshold = WINDOW * stride);
    (table, host)
}

fn garbage(n: usize) {
    for i in 0..n {
        drop(Gc::new(i as u64));
    }
}

#[test]
fn remembered_edge_survives_both_passes_without_rewriting() {
    let (table, host) = prepare(NurseryPolicy::Adaptive);
    host.push(Gc::new(123));
    garbage(WINDOW);
    let first = metrics();
    assert_eq!(first.survivor_cohorts, 1);
    assert!(first.survivor_bytes > 0);
    // The old source did not change. Still needed on the second minor.
    garbage(WINDOW);
    assert_eq!(metrics().remembered_objects, first.remembered_objects + 1);
    assert_eq!(metrics().survivor_bytes, 0);
    assert_eq!(*host.borrow()[0], 123);
    // No benefit on the second pass. Stop retaining for a while.
    host.push(Gc::new(234));
    garbage(WINDOW - 1);
    assert_eq!(metrics().survivor_cohorts, 1);
    assert_eq!(*host.borrow()[1], 234);
    drop((host, table));
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}

#[test]
fn second_pass_prunes_a_short_lived_cohort() {
    let (_table, host) = prepare(NurseryPolicy::TwoPass);
    host.push(Gc::new(12));
    garbage(WINDOW);
    let bytes = metrics().survivor_bytes;
    assert_ne!(bytes, 0);
    drop(host.pop().unwrap());
    garbage(WINDOW);
    assert_eq!(metrics().aged_reclaimed_bytes, bytes);
    assert_eq!(metrics().live_objects, 3); // table, host, last allocation
    assert_eq!(metrics().survivor_bytes, 0);
}

#[test]
fn changing_policy_does_not_discard_an_existing_cohort() {
    let (_table, host) = prepare(NurseryPolicy::TwoPass);
    host.push(Gc::new(7));
    garbage(WINDOW);
    assert_ne!(metrics().survivor_bytes, 0);
    set_nursery_policy(NurseryPolicy::Eager);
    let guard = host.borrow();
    let r: &u64 = &guard[0];
    garbage(WINDOW);
    assert_eq!(*r, 7);
    assert_eq!(metrics().survivor_bytes, 0);
    assert_eq!(metrics().survivor_cohorts, 1);
    collect_young();
    assert_eq!(*r, 7);
}

#[test]
fn explicit_minor_promotes_the_retained_cohort_and_releases_stale_sources() {
    let (_table, host) = prepare(NurseryPolicy::TwoPass);
    host.push(Gc::new(7));
    garbage(WINDOW);
    assert_ne!(metrics().survivor_bytes, 0);
    collect_young();
    assert_eq!(metrics().survivor_bytes, 0);
    let before = metrics();
    collect_young();
    assert_eq!(metrics().remembered_objects, before.remembered_objects);
    assert_eq!(*host.borrow()[0], 7);
}

#[test]
fn high_survival_is_resampled_even_if_the_application_goes_cold() {
    let (table, host) = prepare(NurseryPolicy::Adaptive);
    for i in 0..WINDOW {
        host.push(Gc::new(i as u64));
    }
    for _ in 0..5 {
        // Keep writing a new edge but immediately erase it. This simulates
        // a phase change while the dirty set still looks busy.
        host.push(Gc::new(77));
        drop(host.pop());
        garbage(WINDOW - 1);
    }
    assert_eq!(metrics().bulk_promotions, 3);
    assert_eq!(metrics().bulk_promoted_bytes, 3 * WINDOW * 16);
    assert_eq!(metrics().minor_collections, 2);
    assert_eq!(*host.borrow()[10], 10);
    // Even the garbage kept by conservative promotion must be collectible.
    force_collect();
    assert_eq!(metrics().live_objects, WINDOW + 2);
    drop((host, table));
    force_collect();
    assert_eq!(metrics().reserved_bytes, 0);
}

#[test]
fn conservative_promotion_does_not_skip_known_callbacks() {
    thread_local!(static DONE: Cell<usize> = const { Cell::new(0) });
    #[derive(Trace)]
    struct Notify(u64);
    impl Finalize for Notify {
        fn finalize(&self) {
            DONE.set(DONE.get() + self.0 as usize);
        }
    }
    let (_table, host) = prepare(NurseryPolicy::Adaptive);
    for i in 0..WINDOW {
        host.push(Gc::new(i as u64));
    }
    host.push(Gc::new(77));
    for _ in 0..WINDOW - 1 {
        drop(Gc::new(Notify(1)));
    }
    drop(Gc::new(9u64));
    assert_eq!(DONE.get(), WINDOW - 1);
    assert_eq!(metrics().bulk_promotions, 0);
}

#[test]
fn active_writer_stays_rooted_during_a_second_survival_test() {
    let (_table, host) = prepare(NurseryPolicy::TwoPass);
    host.push(Gc::new(8));
    let mut guard = host.borrow_mut();
    garbage(WINDOW);
    assert!(metrics().survivor_bytes > 0);
    guard.push(Gc::new(9));
    garbage(WINDOW - 1);
    assert_eq!(*guard[0] + *guard[1], 17);
    drop(guard);
    force_collect();
    assert_eq!(*host.borrow()[0], 8);
}

#[test]
fn many_dirty_hosts_do_not_cause_a_second_scan_of_one_survivor() {
    let (_table, host) = prepare(NurseryPolicy::Adaptive);
    configure(|c| c.threshold = usize::MAX);
    let hosts: Vec<Host> = (0..90).map(|_| Gc::new(GcCell::new(vec![]))).collect();
    force_collect();
    configure(|c| c.threshold = WINDOW * 16);
    let child = Gc::new(42);
    for h in &hosts {
        h.push_ref(&child);
    }
    drop(child);
    garbage(WINDOW);
    assert_eq!(metrics().remembered_objects, 90);
    assert_eq!(metrics().survivor_bytes, 0);
    garbage(WINDOW);
    assert_eq!(metrics().remembered_objects, 90);
    assert_eq!(*hosts[0].borrow()[0], 42);
    drop(host);
}
