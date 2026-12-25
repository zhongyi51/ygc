//! Count outer task polls for uncontended locks in Tokio 1.54.2.
//! Exactly one spawned task uses private locks. No GC, timers or I/O.
//! Run with cargo run --locked --release --example cooperation in shared/lab.
use std::future::{poll_fn, Future};
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tokio::runtime::Builder;

#[derive(Clone, Copy)]
enum Method {
    Parking,
    Await,
    TryFirst,
}

async fn run(method: Method, steps: usize) -> Vec<usize> {
    let sync = parking_lot::RwLock::new(0);
    let gate = tokio::sync::RwLock::new(0);
    let done = AtomicUsize::new(0);
    let mut work = pin!(async {
        for i in 1..=steps {
            let observed = match method {
                Method::Parking => {
                    *sync.write() = i;
                    *sync.read()
                }
                Method::Await => {
                    *gate.write().await = i;
                    *gate.read().await
                }
                Method::TryFirst => {
                    match gate.try_write() {
                        Ok(mut guard) => *guard = i,
                        Err(_) => *gate.write().await = i,
                    }
                    match gate.try_read() {
                        Ok(guard) => *guard,
                        Err(_) => *gate.read().await,
                    }
                }
            };
            assert_eq!(observed, i);
            done.store(i, Relaxed);
        }
    });
    let mut cuts = Vec::new();
    poll_fn(|cx| {
        let state = work.as_mut().poll(cx);
        cuts.push(done.load(Relaxed));
        state
    })
    .await;
    cuts
}

fn main() {
    println!("runtime,method,pairs,tasks,min_polls,max_polls,min_first_pairs,max_first_pairs");
    for (name, mut builder) in [
        ("local", Builder::new_current_thread()),
        ("multi", Builder::new_multi_thread()),
    ] {
        let rt = builder.worker_threads(3).build().unwrap();
        for steps in [128, 4096] {
            for (method, label) in [
                (Method::Parking, "parking"),
                (Method::Await, "await"),
                (Method::TryFirst, "fast-await"),
            ] {
                let mut polls = Vec::new();
                let mut first = Vec::new();
                for _ in 0..32 {
                    let task = rt.spawn(run(method, steps));
                    let cuts = rt.block_on(task).unwrap();
                    assert_eq!(cuts.last(), Some(&steps));
                    first.push(cuts[0]);
                    polls.push(cuts.len());
                }
                println!(
                    "{name},{label},{steps},{},{},{},{},{}",
                    polls.len(),
                    polls.iter().min().unwrap(),
                    polls.iter().max().unwrap(),
                    first.iter().min().unwrap(),
                    first.iter().max().unwrap()
                );
            }
        }
    }
}
