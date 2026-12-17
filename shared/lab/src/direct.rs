//! Direct feature control. Use exactly the same synchronous workloads as
//! main.rs, without installing a collector configuration, a history ring,
//! a Tokio runtime or any statistics hooks.
use api as heap;
use std::{hint::black_box, time::Instant};

// The study also provides async-only packet and scheduling helpers.
#[allow(dead_code, unused_imports)]
mod work;

fn run(case: &str, count: u32, batch: u32) -> (u32, Vec<u64>) {
    let mut lane = work::Lane::new(case, 0, 16_384, work::Shared::None);
    let mut samples = Vec::with_capacity((count / batch) as usize);
    for i in (0..count).step_by(batch as usize) {
        let start = Instant::now();
        lane.run(i, i + batch);
        samples.push(start.elapsed().as_nanos() as u64);
    }
    (lane.finish(), samples)
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let case = &args[1];
    let count: u32 = args[2].parse().unwrap();
    let batch: u32 = args[3].parse().unwrap();
    assert_eq!(count % (8 * batch), 0);
    for _ in 0..3 {
        black_box(run(case, count / 8, batch));
        heap::force_collect();
    }
    let start = Instant::now();
    let (checksum, samples) = black_box(run(case, count, batch));
    let wall = start.elapsed().as_nanos();
    let drain = Instant::now();
    heap::force_collect();
    let drain = drain.elapsed().as_nanos();
    println!("{} {checksum} {wall} {drain}", heap::CONCURRENT);
    for sample in samples {
        print!("{sample} ");
    }
    println!();
}
