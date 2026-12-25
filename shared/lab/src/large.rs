//! Same hot graph as the main benchmark, with a much larger pre-tenured
//! live set. Keep setup, request time and final disposal separate.
use api as heap;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{watch, Barrier};

#[path = "large/indexed.rs"]
mod indexed;
#[allow(dead_code)]
mod work;
use heap::{budgeted, configure, force_collect, history, stats, Config, Schedule};
use indexed::Graph;

const LANES: u32 = 16;
const BATCH: u32 = 128;

fn elapsed(t: Instant) -> u64 {
    t.elapsed().as_nanos() as u64
}

fn cpu_ns() -> u64 {
    let mut t = std::mem::MaybeUninit::uninit();
    // SAFETY: clock_gettime initializes one timespec on success.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, t.as_mut_ptr()) };
    assert_eq!(rc, 0);
    let t = unsafe { t.assume_init() };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

struct Output {
    checksum: u32,
    latency: Vec<(u64, u64)>,
}

async fn mutate(mut lane: Graph, n: u32) -> Output {
    let mut latency = Vec::with_capacity((n / BATCH) as usize);
    for i in (0..n).step_by(BATCH as usize) {
        let start = Instant::now();
        lane.run(i, i + BATCH);
        let value = lane.borrow_value();
        let batch = elapsed(start);
        tokio::task::yield_now().await;
        black_box(*value);
        latency.push((batch, elapsed(start)));
    }
    Output {
        checksum: lane.finish(),
        latency,
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 3)]
async fn main() {
    let arg: Vec<_> = std::env::args().collect();
    assert!(
        (5..=6).contains(&arg.len()),
        "engine total_anchors steps old_slice_rows [layout]"
    );
    let layout = arg.get(5).map_or("managed", String::as_str);
    let anchors = arg[2].parse::<u32>().unwrap();
    let steps = arg[3].parse::<u32>().unwrap();
    assert!(anchors.is_power_of_two() && anchors >= LANES);
    assert!(steps > 0 && steps % (LANES * BATCH) == 0);
    let engine = arg[1].as_str();
    assert_eq!(layout == "owned", engine == "native");
    let managed_anchors = if layout == "managed" { anchors } else { 0 };
    let pairs = if layout == "owned" { 0 } else { steps };
    let paced = matches!(engine, "budget" | "dual" | "paced-slice");
    configure(Config {
        schedule: match engine {
            "bg" | "budget" => Schedule::Background,
            "dual" => Schedule::Overlap,
            "native" => Schedule::Manual,
            "paced-slice" => Schedule::Sliced,
            "inline" => Schedule::Inline,
            _ => panic!("invalid engine"),
        },
        old_slice_objects: arg[4].parse::<usize>().unwrap(),
        history: 65536,
        ..Config::default()
    })
    .unwrap();
    let begin = Instant::now();
    let ready = Arc::new(Barrier::new((LANES + 1) as usize));
    let (tx, go) = watch::channel(false);
    let mut jobs = Vec::new();
    for lane in 0..LANES {
        let layout = layout.to_owned();
        let ready = ready.clone();
        let mut go = go.clone();
        jobs.push(tokio::spawn(async move {
            let graph = Graph::new(&layout, lane, anchors / LANES);
            ready.wait().await;
            go.changed().await.unwrap();
            let work = mutate(graph, steps / LANES);
            if paced {
                budgeted(work).await
            } else {
                work.await
            }
        }));
    }
    ready.wait().await;
    // Await the exact setup report even if an automatic pass races us.
    let setup = heap::collect_async().await;
    assert_eq!(setup.retained, managed_anchors as usize);
    assert_eq!(setup.edges, managed_anchors as usize * 4);
    let pre = stats();
    assert_eq!(pre.live, managed_anchors as usize);
    assert_eq!(pre.pending_bytes, 0);
    let mut output = Vec::with_capacity(LANES as usize);
    let setup_ns = elapsed(begin);
    let c0 = cpu_ns();
    let start = Instant::now();
    tx.send(true).unwrap();
    for job in jobs {
        output.push(job.await.unwrap());
    }
    let work_ns = elapsed(start);
    let done = stats();
    let drain = Instant::now();
    force_collect();
    let drain_ns = elapsed(drain);
    let cpu = cpu_ns() - c0;
    let end = stats();
    assert_eq!(
        (
            end.live,
            end.drop_panics,
            end.pending_bytes,
            end.quarantined
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(
        end.allocated,
        u64::from(managed_anchors) + u64::from(pairs) * 2
    );
    assert_eq!(end.allocated, end.reclaimed);
    assert_eq!(end.allocated_bytes, end.reclaimed_bytes);
    let checksum = output
        .iter()
        .fold(0u32, |v, lane| v.rotate_left(5) ^ lane.checksum);
    let reports: Vec<_> = history()
        .into_iter()
        .filter(|r| r.sequence > pre.cycles && r.sequence <= end.cycles)
        .collect();
    assert_eq!(reports.len() as u64, end.cycles - pre.cycles);
    let max_slice = reports
        .iter()
        .map(|r| r.max_slice.as_nanos())
        .max()
        .unwrap_or(0);
    let max_old = reports
        .iter()
        .filter(|r| r.full && !r.explicit)
        .map(|r| r.total.as_nanos())
        .max()
        .unwrap_or(0);
    println!("LARGE {checksum} {setup_ns} {work_ns} {drain_ns} {cpu} {} {} {} {} {} {} {} {} {} {max_slice} {max_old}",
        end.reclaimed, done.pending_bytes, done.live_bytes, end.cycles - pre.cycles,
        end.major - pre.major - 1, end.slices - pre.slices, end.paced - pre.paced,
        end.examined - pre.examined, end.edges - pre.edges
    );
    for (field, index) in [("BATCH", 0), ("ROUND", 1)] {
        print!("{field}");
        for lane in &output {
            for &(batch, round) in &lane.latency {
                print!(" {}", if index == 0 { batch } else { round });
            }
        }
        println!();
    }
}
