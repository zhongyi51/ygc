//! Control for applications that can partition all ownership by actor.
//! Every OS thread has a separate Tokio LocalSet and its own ygc heap.
//! No managed value crosses threads. The only merged data are integers.
use super::{
    cpu, heap, line, ns, task, watch, Arc, Barrier, Builder, Instant, Output, Params, Shared,
};
use std::sync::Barrier as Gate;

struct Partial {
    lanes: Vec<(u32, Output)>,
    metrics: [u64; 6],
    cycles: u64,
    active: u64,
}

async fn partition(p: &Params, index: usize, ready: Arc<Barrier>) -> (Vec<(u32, Output)>, u64) {
    let (tx, go) = watch::channel(false);
    let mut joins = Vec::new();
    for lane in (index as u32..p.tasks).step_by(p.threads) {
        let worker = task(
            p.clone(),
            lane,
            ready.clone(),
            go.clone(),
            Shared::None,
            None,
        );
        joins.push((lane, tokio::task::spawn_local(worker)));
    }
    ready.wait().await;
    let clock = Instant::now();
    tx.send(true).unwrap();
    let mut results = Vec::new();
    for (id, job) in joins {
        results.push((id, job.await.unwrap()));
    }
    (results, ns(clock.elapsed()))
}

fn run(p: &Params, index: usize, gates: &Gate, ready: Arc<Barrier>) -> Partial {
    let rt = Builder::new_current_thread().enable_time().build().unwrap();
    let invoke = |params: &Params| {
        tokio::task::LocalSet::new().block_on(&rt, partition(params, index, ready.clone()))
    };
    if p.warm != 0 {
        let warm = Params {
            count: p.warm,
            ..p.clone()
        };
        std::hint::black_box(invoke(&warm));
        heap::force_collect();
    }
    let initial = heap::stats();
    let before = heap::metrics();
    gates.wait();
    gates.wait();
    let (lanes, active) = invoke(p);
    gates.wait();
    gates.wait();
    heap::force_collect();
    gates.wait();
    gates.wait();
    let after = heap::metrics();
    let now = heap::stats();
    assert_eq!(now.bytes_allocated, 0);
    Partial {
        lanes,
        active,
        cycles: (now.collections_performed - initial.collections_performed) as u64,
        metrics: [
            after.minor_collections - before.minor_collections,
            after.major_collections - before.major_collections,
            after.traced_objects - before.traced_objects,
            after.finalized_objects - before.finalized_objects,
            after.remarks - before.remarks,
            after.reclaimed_objects - before.reclaimed_objects,
        ]
        .map(|v| v as u64),
    }
}

pub(super) fn measure(p: &Params) {
    assert!(p.tasks as usize % p.threads == 0 && p.no_probe);
    assert!(matches!(
        p.case.as_str(),
        "vm" | "vm-borrow" | "graph" | "graph-hot" | "graph-inline" | "graph-hot-inline"
    ));
    let ready = Arc::new(Barrier::new(p.threads + p.tasks as usize));
    let gates = Gate::new(p.threads + 1);
    let (wall, drain, cpu, parts) = std::thread::scope(|scope| {
        let mut joins = Vec::new();
        for idx in 0..p.threads {
            let ready = ready.clone();
            let gates = &gates;
            joins.push(scope.spawn(move || run(p, idx, gates, ready)));
        }
        gates.wait();
        let c0 = cpu();
        let start = Instant::now();
        gates.wait();
        gates.wait();
        let split = Instant::now();
        gates.wait();
        gates.wait();
        let end = Instant::now();
        let cpu = cpu() - c0;
        gates.wait();
        let parts = joins
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>();
        (ns(split - start), ns(end - split), cpu, parts)
    });
    let mut metrics = [0u64; 6];
    let mut cycles = 0;
    let mut all = Vec::new();
    let mut out = Output::default();
    for part in parts {
        for (slot, delta) in metrics.iter_mut().zip(part.metrics) {
            *slot += delta;
        }
        cycles += part.cycles;
        out.active = out.active.max(part.active);
        all.extend(part.lanes);
    }
    all.sort_unstable_by_key(|(id, _)| *id);
    for (_, lane) in all {
        out.merge(lane);
    }
    assert_eq!(out.moves, 0);
    println!("RESULT {} {wall} {drain} {cpu} {} 0 0", out.sum, out.active);
    println!("CYCLES {cycles}");
    println!("XFER 0 0 0 0 0");
    line("TLS", &metrics);
    line("BATCH", &out.service);
    line("RESUME", &out.resume);
    line("ROUND", &out.round);
}
