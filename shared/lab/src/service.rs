//! Fixed-rate burst arrivals, one spawned task per request, one simulated I/O
//! (Tokio timer) per handler. Ingress is open loop, with no dropped requests.
//! Record time from the intended arrival, including lateness of the driver.
use super::{ns, Lane, Output, Params, Shared, Transfers};
use std::hint::black_box;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const BURST: u32 = 16;
const PERIOD: Duration = Duration::from_micros(160 * BURST as u64);
const IO: Duration = Duration::from_millis(1);

#[cfg(feature = "arrivals")]
fn burst_period() -> Duration {
    std::env::var("YGC_BURST_US")
        .map(|s| Duration::from_micros(s.parse().unwrap()))
        .unwrap_or(PERIOD)
}

#[cfg(feature = "arrivals")]
pub(super) fn report_period() {
    println!("PERIOD {BURST} {}", burst_period().as_micros());
    println!(
        "LIMITS {} {}",
        concurrent_requests(),
        std::env::var("YGC_WAKE_GROUP").unwrap_or_else(|_| "default".into())
    );
}

#[cfg(feature = "arrivals")]
fn concurrent_requests() -> usize {
    std::env::var("YGC_INFLIGHT")
        .map(|s| s.parse().unwrap())
        .unwrap_or(0)
}

struct Request {
    index: u32,
    due: Instant,
    sent: Instant,
}
struct Response {
    sum: u32,
    transfers: Transfers,
    moved: bool,
    service: u64,
    resume: u64,
    round: u64,
    driver: u64,
    queue: u64,
    latency: u64,
}

async fn serve(request: Request, shared: Shared, params: std::sync::Arc<Params>) -> Response {
    let first = Instant::now();
    let tid = std::thread::current().id();
    let mut lane =
        (params.case != "timer").then(|| Lane::new(&params.case, request.index, 1024, shared));
    let split = params.batch / 2;
    let marker = super::work::INITIAL ^ request.index;
    let live = if let Some(lane) = &mut lane {
        lane.run(0, split);
        lane.borrow_value()
    } else {
        &marker
    };
    let suspend = Instant::now();
    tokio::time::sleep(IO).await;
    let resume = Instant::now();
    black_box(*live);
    let (sum, transfers) = if let Some(mut lane) = lane {
        lane.run(split, params.batch);
        let transfers = std::mem::take(&mut lane.transfers);
        (lane.finish(), transfers)
    } else {
        (marker, Transfers::default())
    };
    let moved = tid != std::thread::current().id();
    let end = Instant::now();
    Response {
        sum,
        transfers,
        moved,
        service: ns(suspend - first) + ns(end - resume),
        resume: ns(resume - suspend),
        round: ns(end - first),
        driver: ns(request.sent - request.due),
        queue: ns(first - request.sent),
        latency: ns(end - request.due),
    }
}

pub(super) async fn run(params: &Params) -> Output {
    assert_eq!(params.count, params.batch * params.tasks);
    assert!(
        params.case.starts_with("hub")
            || matches!(params.case.as_str(), "vm" | "vm-borrow" | "timer")
    );
    assert_ne!(params.mode, "shards");
    let count = params.tasks;
    let params = std::sync::Arc::new(params.clone());
    let shared = Shared::new(&params.case);
    let (ingress, mut queue) = mpsc::unbounded_channel::<Request>();
    let mut tasks = Vec::with_capacity(count as usize);
    #[cfg(feature = "arrivals")]
    let period = burst_period();
    #[cfg(feature = "arrivals")]
    let permits = match concurrent_requests() {
        0 => None,
        n => Some(std::sync::Arc::new(tokio::sync::Semaphore::new(n))),
    };
    #[cfg(not(feature = "arrivals"))]
    let period = PERIOD;
    let start = Instant::now();
    let driver = std::thread::spawn(move || {
        for base in (0..count).step_by(BURST as usize) {
            let due = start + period * (base / BURST);
            loop {
                let remaining = due.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(remaining);
            }
            for index in base..count.min(base + BURST) {
                let sent = Instant::now();
                assert!(ingress.send(Request { index, due, sent }).is_ok());
            }
        }
    });
    while let Some(req) = queue.recv().await {
        assert_eq!(req.index as usize, tasks.len());
        // Arrival times are independent of admission. The driver keeps
        // submitting, so any wait here is charged to this request's queue.
        #[cfg(feature = "arrivals")]
        let slot = match &permits {
            Some(gate) => Some(gate.clone().acquire_owned().await.unwrap()),
            None => None,
        };
        let handle = serve(req, shared.clone(), params.clone());
        #[cfg(feature = "shared")]
        let handle = {
            let budget = params.budget();
            async move {
                if budget {
                    super::heap::budgeted(handle).await
                } else {
                    handle.await
                }
            }
        };
        #[cfg(feature = "arrivals")]
        let handle = async move {
            let result = handle.await;
            drop(slot);
            result
        };
        if params.mode == "local" {
            tasks.push(tokio::task::spawn_local(handle));
        } else {
            #[cfg(feature = "shared")]
            tasks.push(tokio::spawn(handle));
            #[cfg(not(feature = "shared"))]
            unreachable!();
        }
    }
    driver.join().unwrap();
    assert_eq!(tasks.len(), count as usize);
    let mut out = Output::default();
    // Join in submission order for a deterministic aggregate. All responses
    // have per-handler timestamps, independent of this join order.
    for task in tasks {
        let r = task.await.unwrap();
        out.sum = out.sum.rotate_left(5) ^ r.sum;
        out.transfers.add(r.transfers);
        out.moves += u64::from(r.moved);
        out.service.push(r.service);
        out.resume.push(r.resume);
        out.round.push(r.round);
        out.driver.push(r.driver);
        out.queue.push(r.queue);
        out.deadline.push(r.latency);
    }
    out.transfers.add(shared.finish());
    out.active = ns(start.elapsed());
    out
}
