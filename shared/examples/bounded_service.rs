//! Separate bounds on ingress, running requests and GC work.
//! Run with cargo run --locked --features tokio --example bounded_service
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use ygc_shared::{budgeted, collect_async, configure, stats, Config, Gc, GcCell, Schedule, Trace};

const REQUESTS: u64 = 4096;
const IN_FLIGHT: usize = 64;
const RECENT: usize = 32;

#[derive(Trace)]
struct State {
    recent: GcCell<VecDeque<Gc<Call>>>,
}

#[derive(Trace)]
struct Call {
    input: u64,
    state: Gc<State>,
}

async fn serve(input: u64, state: Gc<State>) -> u64 {
    let call = Gc::new(Call { input, state });
    // An ordinary borrow remains valid over suspension. No lock is held.
    let n = &call.input;
    tokio::time::sleep(Duration::from_millis(1)).await;
    let result = *n + 1;
    // The most recent calls form cycles with State.
    let mut recent = call.state.recent.borrow_mut();
    if recent.len() == RECENT {
        recent.pop_front();
    }
    recent.push_back(call.clone());
    result
}

#[tokio::main(worker_threads = 3)]
async fn main() {
    configure(Config {
        schedule: Schedule::Sliced,
        nursery_bytes: 16 * 1024,
        pace_bytes: 64 * 1024,
        ..Config::default()
    })
    .unwrap();
    let state = Gc::new(State {
        recent: GcCell::default(),
    });
    let (tx, mut queue) = mpsc::channel(128);
    let producer = tokio::spawn(async move {
        for n in 0..REQUESTS {
            tx.send(n).await.unwrap();
        }
    });

    let gate = Arc::new(Semaphore::new(IN_FLIGHT));
    let mut tasks = JoinSet::<u64>::new();
    let mut sum = 0;
    while let Some(input) = queue.recv().await {
        // Acquire before spawning. Don't leave a growing number of Futures
        // parked on the semaphore or accumulate completed JoinHandles.
        let slot = gate.clone().acquire_owned().await.unwrap();
        while let Some(done) = tasks.try_join_next() {
            sum += done.unwrap();
        }
        let state = state.clone();
        tasks.spawn(async move {
            let _slot = slot;
            budgeted(serve(input, state)).await
        });
    }
    producer.await.unwrap();
    while let Some(done) = tasks.join_next().await {
        sum += done.unwrap();
    }
    assert_eq!(sum, REQUESTS * (REQUESTS + 1) / 2);
    assert_eq!(state.recent.borrow().len(), RECENT);
    drop(state);
    collect_async().await;
    let end = stats();
    assert_eq!((end.live, end.pending_bytes, end.drop_panics), (0, 0, 0));
    assert_eq!((end.allocated, end.reclaimed), (REQUESTS + 1, REQUESTS + 1));
    println!("{REQUESTS} responses, {} reclaimed records", end.reclaimed);
}
