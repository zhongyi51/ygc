#![allow(non_local_definitions)] // rust-gc 0.5.1's derive
mod service;
#[cfg(feature = "local")]
mod shards;
mod work;

#[cfg(feature = "facade")]
use api as heap;
#[cfg(feature = "upstream")]
use gc as heap;
#[cfg(all(feature = "local", not(feature = "facade")))]
use ygc as heap;
#[cfg(all(feature = "shared", not(feature = "facade")))]
use ys as heap;

// Preserve the study's six-column format even when the 0.2 API has no
// finalizers, resurrection, or associated counters.
#[cfg(feature = "local")]
fn tls_delta(before: &heap::GcMetrics, after: &heap::GcMetrics) -> [usize; 6] {
    #[cfg(feature = "facade")]
    let (finalized, remarks) = (0, 0);
    #[cfg(not(feature = "facade"))]
    let (finalized, remarks) = (
        after.finalized_objects - before.finalized_objects,
        after.remarks - before.remarks,
    );
    [
        after.minor_collections - before.minor_collections,
        after.major_collections - before.major_collections,
        after.traced_objects - before.traced_objects,
        finalized,
        remarks,
        after.reclaimed_objects - before.reclaimed_objects,
    ]
}

use std::hint::black_box;
use std::sync::Arc;
#[path = "../../src/once.rs"]
pub mod once;
use once::OnceLock;
use std::time::{Duration, Instant};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, watch, Barrier};
use work::{Lane, Packet, Shared, Transfers};

#[derive(Clone)]
struct Params {
    schedule: String,
    mode: String,
    case: String,
    count: u32,
    batch: u32,
    tasks: u32,
    threads: usize,
    warm: u32,
    no_probe: bool,
    service: bool,
}

impl Params {
    fn read() -> Self {
        let a: Vec<_> = std::env::args().collect();
        assert_eq!(
            a.len(),
            9,
            "schedule mode case count batch tasks threads warm"
        );
        let p = Self {
            schedule: a[1].clone(),
            mode: a[2].clone(),
            case: a[3].clone(),
            count: a[4].parse().unwrap(),
            batch: a[5].parse().unwrap(),
            tasks: a[6].parse().unwrap(),
            threads: a[7].parse().unwrap(),
            warm: a[8].parse().unwrap(),
            no_probe: std::env::var_os("YGC_NO_PROBE").is_some(),
            service: std::env::var_os("YGC_SERVICE").is_some(),
        };
        assert_eq!(p.count % (p.tasks * p.batch), 0);
        if p.service {
            assert!(matches!(p.mode.as_str(), "local" | "multi"));
            assert_eq!(p.warm % p.batch, 0);
            assert_eq!(p.count, p.tasks * p.batch);
        } else {
            assert_eq!(p.warm % (p.tasks * p.batch), 0);
        }
        if p.mode == "sync" {
            assert_eq!((p.threads, p.tasks), (1, 1));
            assert!(!p.case.starts_with("hub") && p.case != "vm-send");
        }
        if p.mode == "local" {
            assert_eq!(p.threads, 1);
        }
        assert!(matches!(
            p.mode.as_str(),
            "sync" | "local" | "multi" | "shards"
        ));
        assert!(p.mode != "shards" || cfg!(feature = "local"));
        assert!(
            p.mode != "multi" || cfg!(feature = "shared"),
            "multi requires Send"
        );
        p
    }

    #[cfg(feature = "shared")]
    fn budget(&self) -> bool {
        matches!(self.schedule.as_str(), "budget" | "dual" | "paced-slice")
    }
    fn configure(&self) {
        #[cfg(feature = "shared")]
        {
            use heap::{Config, Schedule};
            let mut config = Config {
                schedule: match self.schedule.as_str() {
                    "bg" | "pace" | "budget" => Schedule::Background,
                    "overlap" | "dual" => Schedule::Overlap,
                    "sliced" | "paced-slice" => Schedule::Sliced,
                    "inline" => Schedule::Inline,
                    "manual" | "clock" => Schedule::Manual,
                    s => panic!("unknown schedule {s}"),
                },
                history: 8192,
                ..Config::default()
            };
            for (name, field) in [
                ("YGC_NURSERY", &mut config.nursery_bytes),
                ("YGC_OLD", &mut config.min_old_growth),
                ("YGC_PACE", &mut config.pace_bytes),
                ("YGC_WAKE_GROUP", &mut config.pace_wake_limit),
                ("YGC_BATCH", &mut config.batch_objects),
                ("YGC_SLICE", &mut config.old_slice_objects),
            ] {
                if let Ok(s) = std::env::var(name) {
                    *field = s.parse().unwrap();
                }
            }
            heap::configure(config).unwrap();
        }
        #[cfg(feature = "local")]
        assert_eq!(self.schedule, "tls");
        #[cfg(feature = "upstream")]
        assert_eq!(self.schedule, "gc");
    }

    fn runtime(&self) -> Option<Runtime> {
        match self.mode.as_str() {
            "sync" => None,
            "local" => Some(Builder::new_current_thread().enable_time().build().unwrap()),
            _ => Some(
                Builder::new_multi_thread()
                    .worker_threads(self.threads)
                    .enable_time()
                    .build()
                    .unwrap(),
            ),
        }
    }

    fn run(&self, runtime: Option<&Runtime>) -> Output {
        if let Some(rt) = runtime {
            if self.mode == "local" {
                tokio::task::LocalSet::new().block_on(rt, asynchronous(self))
            } else {
                rt.block_on(asynchronous(self))
            }
        } else {
            let mut lane = Lane::new(&self.case, 0, 16384, Shared::None);
            let mut out = Output::default();
            out.service.reserve((self.count / self.batch) as usize);
            let start = Instant::now();
            for i in (0..self.count).step_by(self.batch as usize) {
                let batch = Instant::now();
                lane.run(i, i + self.batch);
                out.service.push(ns(batch.elapsed()));
            }
            out.active = ns(start.elapsed());
            out.sum = lane.finish();
            out
        }
    }
}

#[inline]
fn ns(d: Duration) -> u64 {
    d.as_nanos() as u64
}

#[derive(Default)]
struct Output {
    sum: u32,
    active: u64,
    moves: u64,
    transfers: Transfers,
    mail: u64,
    mail_cross: u64,
    paced: u64,
    service: Vec<u64>,
    resume: Vec<u64>,
    round: Vec<u64>,
    queue: Vec<u64>,
    deadline: Vec<u64>,
    driver: Vec<u64>,
}

impl Output {
    fn merge(&mut self, mut lane: Output) {
        self.sum = self.sum.rotate_left(5) ^ lane.sum;
        self.moves += lane.moves;
        self.transfers.add(lane.transfers);
        self.mail += lane.mail;
        self.mail_cross += lane.mail_cross;
        self.paced += lane.paced;
        self.service.append(&mut lane.service);
        self.resume.append(&mut lane.resume);
        self.round.append(&mut lane.round);
    }
}

async fn task(
    p: Params,
    idx: u32,
    ready: Arc<Barrier>,
    mut go: watch::Receiver<bool>,
    shared: Shared,
    tx: Option<mpsc::Sender<Packet>>,
) -> Output {
    // All lanes use the same node count and seed in both executor modes.
    let mut lane = Lane::new(&p.case, idx, 1024, shared);
    let steps = p.count / p.tasks;
    let cap = (steps / p.batch) as usize;
    let mut out = Output {
        service: Vec::with_capacity(cap),
        resume: Vec::with_capacity(cap),
        round: Vec::with_capacity(cap),
        ..Output::default()
    };
    ready.wait().await;
    go.changed().await.unwrap();
    for i in (0..steps).step_by(p.batch as usize) {
        let tid = std::thread::current().id();
        let start = Instant::now();
        lane.run(i, i + p.batch);
        let reference = lane.borrow_value();
        let yield_at = Instant::now();
        #[cfg(feature = "shared")]
        if p.schedule == "pace" && heap::pace().await {
            out.paced += 1;
        }
        if let Some(tx) = &tx {
            out.mail += 1;
            out.mail_cross += u64::from(lane.dispatch(tx).await);
        } else {
            tokio::task::yield_now().await;
        }
        black_box(*reference);
        let end = Instant::now();
        out.moves += u64::from(tid != std::thread::current().id());
        out.service.push(ns(yield_at - start));
        out.resume.push(ns(end - yield_at));
        out.round.push(ns(end - start));
    }
    out.transfers = std::mem::take(&mut lane.transfers);
    out.sum = lane.finish();
    out
}

// An unrelated, open-loop request stream. Absolute deadlines expose late
// sends, while the second measurement separates task scheduling from the
// OS timer and producer. Never rebase on the last response.
fn probe(start: Instant, done: Arc<OnceLock<Instant>>) -> tokio::task::JoinHandle<Output> {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Instant)>();
    std::thread::spawn(move || {
        let tick = Duration::from_micros(200);
        let mut due = start + tick;
        loop {
            let wait = due.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            let now = Instant::now();
            if done.get().is_some_and(|&end| due > end) {
                break;
            }
            if now < due {
                continue;
            }
            if tx.send((due, now)).is_err() {
                break;
            }
            due += tick;
        }
    });
    tokio::spawn(async move {
        let mut out = Output::default();
        while let Some((due, sent)) = rx.recv().await {
            let arrived = Instant::now();
            out.queue.push(ns(arrived - sent));
            out.deadline
                .push(ns(arrived.saturating_duration_since(due)));
            out.driver.push(ns(sent.saturating_duration_since(due)));
        }
        out
    })
}

async fn asynchronous(p: &Params) -> Output {
    if p.service {
        return service::run(p).await;
    }
    let ready = Arc::new(Barrier::new(p.tasks as usize + 1));
    let (start, go) = watch::channel(false);
    let shared = Shared::new(&p.case);
    let (tx, actor) = if p.case == "vm-send" {
        let (tx, rx) = mpsc::channel(8);
        let eval = work::evaluate(rx);
        let handle = if p.mode == "local" {
            tokio::task::spawn_local(eval)
        } else {
            #[cfg(feature = "shared")]
            {
                tokio::spawn(eval)
            }
            #[cfg(not(feature = "shared"))]
            unreachable!()
        };
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };
    let mut joins = Vec::new();
    for idx in 0..p.tasks {
        let work = task(
            p.clone(),
            idx,
            ready.clone(),
            go.clone(),
            shared.clone(),
            tx.clone(),
        );
        #[cfg(feature = "shared")]
        let work = {
            let budget = p.budget();
            async move {
                if budget {
                    heap::budgeted(work).await
                } else {
                    work.await
                }
            }
        };
        let handle = if p.mode == "local" {
            tokio::task::spawn_local(work)
        } else {
            #[cfg(feature = "shared")]
            {
                tokio::spawn(work)
            }
            #[cfg(not(feature = "shared"))]
            unreachable!()
        };
        joins.push(handle);
    }
    drop(tx);
    ready.wait().await;
    let done = Arc::new(OnceLock::new());
    let clock = Instant::now();
    let heartbeat = (!p.no_probe).then(|| probe(clock, done.clone()));
    start.send(true).unwrap();
    let mut out = Output::default();
    for join in joins {
        out.merge(join.await.unwrap());
    }
    if let Some(actor) = actor {
        actor.await.unwrap();
        assert_eq!(out.mail, u64::from(p.count / p.batch));
    }
    out.transfers.add(shared.finish());
    if p.case.starts_with("hub") {
        let n = u64::from(p.count / p.tasks);
        let t = u64::from(p.tasks);
        assert_eq!(out.transfers.pairs, u64::from(p.count));
        assert_eq!(
            out.transfers.sum,
            t * n * (16384 + n - 1) + n * t * (t - 1) / 2 * 1_000_003
        );
    }
    let end = Instant::now();
    done.set(end).unwrap();
    out.active = ns(end - clock);
    let Some(heartbeat) = heartbeat else {
        return out;
    };
    let mut hb = heartbeat.await.unwrap();
    // Process every scheduled deadline through the final poll. Exclude
    // a possible extra send racing publication of the stop timestamp.
    let due = (out.active / 200_000) as usize;
    assert!(hb.deadline.len() >= due);
    hb.queue.truncate(due);
    hb.deadline.truncate(due);
    hb.driver.truncate(due);
    (out.queue, out.deadline, out.driver) = (hb.queue, hb.deadline, hb.driver);
    out
}

#[cfg(target_os = "linux")]
fn cpu() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: t is the single valid, writable timespec required by Linux.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) },
        0
    );
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
#[cfg(not(target_os = "linux"))]
fn cpu() -> u64 {
    0
}

fn line(name: &str, items: &[u64]) {
    print!("{name}");
    for x in items {
        print!(" {x}");
    }
    println!();
}
fn main() {
    let p = Params::read();
    p.configure();
    #[cfg(feature = "arrivals")]
    if p.service {
        service::report_period();
    }
    #[cfg(feature = "local")]
    if p.mode == "shards" {
        shards::measure(&p);
        return;
    }
    let rt = p.runtime();
    if p.warm > 0 {
        let warm = Params {
            count: p.warm,
            tasks: if p.service { p.warm / p.batch } else { p.tasks },
            ..p.clone()
        };
        // Cross-language programs use the same three warm rounds.
        for _ in 0..if p.mode == "sync" { 3 } else { 1 } {
            black_box(warm.run(rt.as_ref()));
            heap::force_collect();
        }
    }
    let initial = heap::stats();
    #[cfg(feature = "local")]
    let pre = heap::metrics();
    #[cfg(feature = "sampler")]
    unsafe {
        // SAFETY: the lab links its two no-argument sampler functions
        // together. Only main calls them, once, around the timed run.
        unsafe extern "C" {
            fn ygc_lab_sample_start();
        }
        ygc_lab_sample_start();
    }
    let before_cpu = cpu();
    let t0 = Instant::now();
    let out = black_box(p.run(rt.as_ref()));
    let wall = ns(t0.elapsed());
    #[cfg(feature = "shared")]
    let end_state = heap::stats();
    let cutoff = Instant::now();
    heap::force_collect();
    let drain = ns(cutoff.elapsed());
    let cpu = cpu() - before_cpu;
    #[cfg(feature = "sampler")]
    unsafe {
        // SAFETY: matched with ygc_lab_sample_start above.
        unsafe extern "C" {
            fn ygc_lab_sample_finish();
        }
        ygc_lab_sample_finish();
    }
    let s = heap::stats();
    println!(
        "RESULT {} {wall} {drain} {cpu} {} {} {}",
        out.sum, out.active, out.moves, out.paced
    );
    println!(
        "XFER {} {} {} {} {}",
        out.transfers.pairs, out.transfers.cross, out.transfers.sum, out.mail, out.mail_cross
    );
    #[cfg(not(feature = "shared"))]
    {
        assert_eq!(s.bytes_allocated, 0);
        println!(
            "CYCLES {}",
            s.collections_performed - initial.collections_performed
        );
    }
    #[cfg(feature = "local")]
    {
        line("TLS", &tls_delta(&pre, &heap::metrics()).map(|n| n as u64));
    }
    #[cfg(feature = "shared")]
    {
        assert_eq!((s.live, s.pending_bytes, s.drop_panics), (0, 0, 0));
        assert_eq!(s.allocated, s.reclaimed);
        println!("OLD {}", s.old_only - initial.old_only);
        println!(
            "DEBT {} {} {}",
            end_state.pending_bytes, end_state.live_bytes, end_state.pool_reserved_bytes
        );
        println!(
            "POOL {} {} {}",
            s.pool_reserved_bytes,
            s.pages_created - initial.pages_created,
            s.paced - initial.paced
        );
        println!("CYCLES {}", s.cycles - initial.cycles);
        line(
            "GC",
            &[
                s.major - initial.major,
                s.examined - initial.examined,
                s.edges - initial.edges,
                s.busy - initial.busy,
                s.invalidations - initial.invalidations,
                s.added - initial.added,
                s.reclaimed - initial.reclaimed,
                s.reclaimed_bytes - initial.reclaimed_bytes,
                ns(s.total - initial.total),
                ns(s.drain - initial.drain),
                ns(s.scan - initial.scan),
                ns(s.mark - initial.mark),
                ns(s.sweep - initial.sweep),
            ],
        );
        let h = heap::history();
        let tail: Vec<_> = h
            .iter()
            .filter(|r| r.sequence > initial.cycles && r.sequence <= s.cycles)
            .collect();
        assert_eq!(tail.iter().filter(|r| r.explicit).count(), 1);
        println!(
            "WINDOW {} {} {} {}",
            tail.len(),
            tail.iter().map(|r| r.new_bytes).max().unwrap_or(0),
            tail.iter().map(|r| r.roots).sum::<usize>(),
            tail.iter().map(|r| r.retained).sum::<usize>()
        );
        println!(
            "SLICES {} {}",
            s.slices - initial.slices,
            tail.iter().map(|r| ns(r.max_slice)).max().unwrap_or(0)
        );
        for (name, full) in [("YOUNG", false), ("MAJOR", true)] {
            line(
                name,
                &tail
                    .iter()
                    .filter(|r| !r.explicit && r.examined != 0 && r.full == full)
                    .map(|r| ns(r.total))
                    .collect::<Vec<_>>(),
            );
        }
        line(
            "FORCE",
            &tail
                .iter()
                .filter(|r| r.explicit)
                .map(|r| ns(r.total))
                .collect::<Vec<_>>(),
        );
    }
    line("BATCH", &out.service);
    line("RESUME", &out.resume);
    line("ROUND", &out.round);
    line("QUEUE", &out.queue);
    line("DEADLINE", &out.deadline);
    line("DRIVER", &out.driver);
}
