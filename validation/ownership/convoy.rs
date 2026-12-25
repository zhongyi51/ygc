//! Controlled scheduling test, compiled by validation/ownership/build.py in each
//! throwaway lab. The writer runs outside Tokio. The unrelated probe
//! neither touches the heap nor waits for the contested reader lock.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Builder;
use ys::{configure, force_collect, Config, Gc, GcCell, Schedule};

const WORKERS: usize = 3;
const READERS: usize = 16;
const WARM: usize = 32;

// Keep the layouts identical to the two scalar workloads. The collector's
// new_bytes reports the header plus inline payload, excluding Vec buffers.
fn layout() {
    use std::mem::size_of;
    use ys::__private::Layout;
    #[derive(ys::Trace)]
    struct Frame {
        binding: u32,
        parent: Option<Gc<Frame>>,
        closure: GcCell<Option<Gc<Frame>>>,
    }
    #[derive(ys::Trace)]
    struct Node {
        id: u32,
        edges: GcCell<Vec<Gc<Node>>>,
    }
    let frame = Gc::new(Frame {
        binding: 0,
        parent: None,
        closure: GcCell::default(),
    });
    let frame_bytes = force_collect().new_bytes;
    let node = Gc::new(Node {
        id: 0,
        edges: GcCell::default(),
    });
    let node_bytes = force_collect().new_bytes;
    drop((frame, node));
    assert_eq!(force_collect().reclaimed, 2);
    println!(
        "{} {} {} {} {} {} {} {}",
        size_of::<Gc<Frame>>(),
        size_of::<GcCell<()>>(),
        size_of::<GcCell<Option<Gc<Frame>>>>(),
        size_of::<GcCell<Vec<Gc<Node>>>>(),
        size_of::<ys::OnceLock<Gc<Node>>>(),
        frame_bytes,
        node_bytes,
        Frame::EDGE_DROP_ONLY as u8
    );
}

fn main() {
    let count: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let hold = Duration::from_micros(1_000);
    configure(Config {
        schedule: Schedule::Manual,
        ..Config::default()
    })
    .unwrap();
    if count == 0 {
        return layout();
    }
    // Count all threads Tokio starts, including replacement workers during
    // block_in_place. This is a total, not a measurement of simultaneous use.
    let threads = Arc::new(AtomicUsize::new(0));
    let counter = threads.clone();
    let rt = Builder::new_multi_thread()
        .on_thread_start(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })
        .worker_threads(WORKERS)
        .build()
        .unwrap();
    let cell = Gc::new(GcCell::new(Gc::new(0usize)));
    let mut samples = Vec::with_capacity(count);
    for i in 0..count + WARM {
        let started = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::with_capacity(READERS);
        let mut write = cell.borrow_mut();
        for _ in 0..READERS {
            let started = started.clone();
            let c = cell.clone();
            tasks.push(rt.spawn(async move {
                started.fetch_add(1, Ordering::Release);
                let guard = c.borrow();
                assert_eq!(**guard, i + 1);
                Instant::now()
            }));
        }
        // At least three readers have entered their task bodies before
        // submitting an otherwise runnable, completely independent task.
        let until = Instant::now() + Duration::from_secs(5);
        while started.load(Ordering::Acquire) < WORKERS {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        let t = Instant::now();
        let probe = rt.spawn(async { Instant::now() });
        std::thread::sleep(hold);
        *write = Gc::new(i + 1);
        let release = t.elapsed();
        drop(write);
        let (delay, last) = rt.block_on(async {
            let delay = probe.await.unwrap().duration_since(t);
            let mut last = Duration::ZERO;
            for reader in tasks {
                last = last.max(reader.await.unwrap().duration_since(t));
            }
            (delay, last)
        });
        if i >= WARM {
            samples.push((release, delay, last));
        }
    }
    drop(cell);
    let report = force_collect();
    assert_eq!(report.reclaimed, count + WARM + 2);
    assert_eq!(report.retained, 0);
    println!("THREADS {}", threads.load(Ordering::Relaxed));
    for (release, delay, last) in samples {
        println!(
            "{} {} {}",
            release.as_nanos(),
            delay.as_nanos(),
            last.as_nanos()
        );
    }
}
