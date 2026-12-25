//! Isolate a contended reference count from the allocator and the marker.
//! Read-only workers can all borrow *one* Gc. A count of one says nothing
//! about the number of threads that can clone through &Gc.
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;
use ys::{configure, force_collect, Config, Gc, Schedule, Trace};

const THREADS: usize = 4;
const BATCH: usize = 256;

#[derive(Trace)]
#[repr(align(128))]
struct Payload(u64);

fn main() {
    let mut args = std::env::args().skip(1);
    let distinct = match args.next().unwrap().as_str() {
        "one" => 1,
        "many" => THREADS,
        _ => unreachable!(),
    };
    let rounds: usize = args.next().unwrap().parse().unwrap();
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    let roots: Vec<_> = (0..distinct).map(|_| Gc::new(Payload(17))).collect();
    assert_eq!(force_collect().retained, distinct);
    let ready = AtomicUsize::new(0);
    let go = AtomicBool::new(false);
    let (time, samples) = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for i in 0..THREADS {
            let (r, ready, go) = (&roots[i % distinct], &ready, &go);
            workers.push(scope.spawn(move || {
                let mut samples = Vec::with_capacity(rounds);
                for _ in 0..4096 {
                    drop(black_box(Gc::clone(black_box(r))));
                }
                ready.fetch_add(1, Ordering::Release);
                while !go.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                for _ in 0..rounds {
                    let t = Instant::now();
                    for _ in 0..BATCH {
                        drop(black_box(Gc::clone(black_box(r))));
                    }
                    samples.push(t.elapsed().as_nanos());
                }
                (Instant::now(), samples)
            }));
        }
        while ready.load(Ordering::Acquire) != THREADS {
            std::thread::yield_now();
        }
        let t = Instant::now();
        go.store(true, Ordering::Release);
        let mut last = t;
        let mut all = Vec::new();
        for worker in workers {
            let (done, batch) = worker.join().unwrap();
            last = last.max(done);
            all.extend(batch);
        }
        ((last - t).as_nanos(), all)
    });
    assert!(roots.iter().all(|r| r.0 == 17));
    drop(roots);
    assert_eq!(force_collect().reclaimed, distinct);
    println!("{time} {BATCH} {THREADS}");
    for ns in samples {
        print!("{ns} ");
    }
    println!();
}
