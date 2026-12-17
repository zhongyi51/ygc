//! Publication and scheduling. Allocation takes one short shard lock.
//! There is one serialized marker, no rendezvous of mutators and no scan
//! of native stacks, thread locals, async frames or runtime queues.
use crate::collector::{Heap, Report};
use crate::raw::Owner;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const SHARDS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Schedule {
    /// Coalesced requests to one dedicated, lazily started OS thread.
    #[default]
    Background,
    /// The allocating thread pays for automatic collection.
    Inline,
    /// Only explicit collections run.
    Manual,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub schedule: Schedule,
    /// Bytes published by one shard that trigger a global nursery scan.
    pub nursery_bytes: usize,
    /// Minimum heap growth before scheduling an automatic full scan.
    pub min_old_growth: usize,
    /// Pending allocation bytes above which async pacing waits for a cycle.
    pub pace_bytes: usize,
    /// Number of recent reports to retain. Zero disables the ring.
    pub history: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schedule: Schedule::Background,
            nursery_bytes: 256 * 1024,
            min_old_growth: 4 * 1024 * 1024,
            pace_bytes: 4 * 1024 * 1024,
            history: 0,
        }
    }
}

/// Cumulative completed work plus a best-effort view of concurrent allocation.
/// Bytes count record headers and inline data, not secondary allocations such
/// as Vec capacities or spare collector buffers.
#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub cycles: u64,
    pub major: u64,
    pub allocated: u64,
    pub allocated_bytes: u64,
    pub reclaimed: u64,
    pub reclaimed_bytes: u64,
    pub drop_panics: u64,
    pub examined: u64,
    pub edges: u64,
    pub busy: u64,
    pub invalidations: u64,
    pub added: u64,
    pub live: usize,
    pub live_bytes: usize,
    pub pending_bytes: usize,
    pub max_drain_bytes: usize,
    pub total: Duration,
    pub max_cycle: Duration,
    pub drain: Duration,
    pub scan: Duration,
    pub mark: Duration,
    pub sweep: Duration,
    pub last: Report,
}

#[derive(Default)]
struct Metrics {
    stats: Stats,
    history: VecDeque<Report>,
}

#[derive(Default)]
struct Buffer {
    entries: Vec<Owner>,
    bytes: usize,
}

#[derive(Default)]
#[repr(align(128))]
struct Shard {
    buffer: Mutex<Buffer>,
    pending: AtomicUsize,
}

#[derive(Default)]
struct State {
    heap: Heap,
    spare: Vec<Owner>,
}

#[derive(Default)]
struct Batch {
    pending: bool,
    full: bool,
    #[cfg(feature = "tokio")]
    waiters: Vec<tokio::sync::oneshot::Sender<Report>>,
}

struct Runtime {
    config: Config,
    shards: [Shard; SHARDS],
    heap: Mutex<State>,
    metrics: Mutex<Metrics>,
    batch: Mutex<Batch>,
    worker: OnceLock<thread::Thread>,
    in_flight: AtomicUsize,
}

static GLOBAL: OnceLock<Runtime> = OnceLock::new();
static NEXT: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static SHARD:usize = NEXT.fetch_add(1,Relaxed)%SHARDS;
    static COLLECTING:Cell<bool> = const { Cell::new(false) };
}

struct Scope;
impl Scope {
    fn enter() -> Self {
        assert!(
            !COLLECTING.replace(true),
            "cannot collect from an object's destructor"
        );
        Self
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        COLLECTING.set(false);
    }
}

impl Runtime {
    fn new(config: Config) -> Self {
        Self {
            config,
            shards: std::array::from_fn(|_| Shard::default()),
            heap: Mutex::default(),
            metrics: Mutex::default(),
            batch: Mutex::default(),
            worker: OnceLock::new(),
            in_flight: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn global() -> &'static Self {
        GLOBAL.get_or_init(|| Self::new(Config::default()))
    }

    fn pending(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| shard.pending.load(Relaxed))
            .sum::<usize>()
            .saturating_add(self.in_flight.load(Relaxed))
    }

    #[cold]
    fn notify(&'static self) {
        let thread = self.worker.get_or_init(|| {
            let handle = thread::Builder::new()
                .name("ygc-collector".to_owned())
                .spawn(move || self.run())
                .expect("failed to start ygc worker");
            handle.thread().clone()
        });
        thread.unpark();
    }

    fn run(&'static self) {
        loop {
            let batch = {
                let mut pending = self.batch.lock().unwrap();
                if !pending.pending {
                    drop(pending);
                    thread::park();
                    continue;
                }
                std::mem::take(&mut *pending)
            };
            let report = self.collect(batch.full.then_some(true));
            #[cfg(feature = "tokio")]
            for waiter in batch.waiters {
                // A custom user waker may panic. Do not lose the GC worker.
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = waiter.send(report);
                })) {
                    crate::collector::discard_panic(payload);
                }
            }
            #[cfg(not(feature = "tokio"))]
            let _ = report;
        }
    }

    #[cold]
    fn automatic(&'static self) {
        match self.config.schedule {
            Schedule::Background => {
                let mut batch = self.batch.lock().unwrap();
                if !batch.pending {
                    batch.pending = true;
                    drop(batch);
                    self.notify();
                }
            }
            Schedule::Inline if !COLLECTING.get() => {
                self.collect(None);
            }
            _ => (),
        }
    }

    fn collect(&self, explicit: Option<bool>) -> Report {
        let _scope = Scope::enter();
        let mut state = self.heap.lock().unwrap();
        let start = Instant::now();
        let State { heap, spare } = &mut *state;
        let mut bytes = 0;
        for shard in &self.shards {
            let mut buffer = shard.buffer.lock().unwrap();
            if buffer.entries.is_empty() {
                continue;
            }
            std::mem::swap(spare, &mut buffer.entries);
            bytes += std::mem::take(&mut buffer.bytes);
            shard.pending.store(0, Relaxed);
            drop(buffer);
            heap.new.append(spare);
        }
        self.in_flight.store(bytes, Relaxed);
        let drained = heap.new.len();
        heap.bytes += bytes;
        let mut report = Report {
            drain: start.elapsed(),
            ..Report::default()
        };
        heap.collect(explicit, self.config.min_old_growth, &mut report);
        report.total = start.elapsed();
        self.in_flight.store(0, Relaxed);

        let mut metrics = self.metrics.lock().unwrap();
        let s = &mut metrics.stats;
        s.cycles += 1;
        s.major += u64::from(report.full);
        s.allocated += drained as u64;
        s.allocated_bytes += bytes as u64;
        s.reclaimed += report.reclaimed as u64;
        s.reclaimed_bytes += report.reclaimed_bytes as u64;
        s.drop_panics += report.drop_panics as u64;
        s.examined += report.examined as u64;
        s.edges += report.edges as u64;
        s.busy += report.busy as u64;
        s.invalidations += report.invalidations as u64;
        s.added += report.added as u64;
        s.live = heap.len();
        s.live_bytes = heap.bytes;
        s.max_drain_bytes = s.max_drain_bytes.max(bytes);
        s.total += report.total;
        s.max_cycle = s.max_cycle.max(report.total);
        s.drain += report.drain;
        s.scan += report.scan;
        s.mark += report.mark;
        s.sweep += report.sweep;
        s.last = report;
        if self.config.history > 0 {
            if metrics.history.len() == self.config.history {
                metrics.history.pop_front();
            }
            metrics.history.push_back(report);
        }
        report
    }
}

/// Install a process-wide configuration before the first use. Returns
/// the requested config on a late call or a zero collection threshold.
pub fn configure(config: Config) -> Result<(), Config> {
    if config.nursery_bytes == 0 || config.min_old_growth == 0 || config.pace_bytes == 0 {
        return Err(config);
    }
    GLOBAL.set(Runtime::new(config)).map_err(|_| config)
}

#[inline]
pub(crate) fn publish(owner: Owner) {
    let runtime = Runtime::global();
    let shard = &runtime.shards[SHARD.with(|index| *index)];
    let mut buffer = shard.buffer.lock().unwrap();
    let old = buffer.bytes;
    let new = old + owner.bytes();
    buffer.entries.push(owner);
    buffer.bytes = new;
    shard.pending.store(new, Relaxed);
    drop(buffer);
    if new >= runtime.config.nursery_bytes && old < runtime.config.nursery_bytes {
        runtime.automatic();
    }
}

/// Collect the entire current cohort synchronously. Concurrent writes may
/// keep garbage alive for another pass. Never call from a GC destructor.
pub fn force_collect() -> Report {
    Runtime::global().collect(Some(true))
}

/// Only scan allocations published since the previous pass.
pub fn collect_young() -> Report {
    Runtime::global().collect(Some(false))
}

/// Snapshot of the last completed collection and an estimate of current debt.
pub fn stats() -> Stats {
    let runtime = Runtime::global();
    let mut s = runtime.metrics.lock().unwrap().stats;
    s.pending_bytes = runtime.pending();
    s
}

/// Most recent reports in completion order. Enable with [Config::history].
pub fn history() -> Vec<Report> {
    Runtime::global()
        .metrics
        .lock()
        .unwrap()
        .history
        .iter()
        .copied()
        .collect()
}

#[cfg(feature = "tokio")]
async fn request(full: bool) -> Report {
    assert!(
        !COLLECTING.get(),
        "cannot collect from an object's destructor"
    );
    let runtime = Runtime::global();
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut batch = runtime.batch.lock().unwrap();
        batch.full |= full;
        batch.pending = true;
        batch.waiters.push(tx);
    }
    runtime.notify();
    rx.await.expect("ygc worker stopped")
}

/// Ask the dedicated worker for a full collection. Pending requests can
/// share a pass. Cancelling the future never interrupts that pass.
#[cfg(feature = "tokio")]
pub async fn collect_async() -> Report {
    request(true).await
}

/// Cooperatively wait for the collector if the nursery backlog exceeds
/// [Config::pace_bytes]. Call at natural async boundaries, without guards.
/// Returns whether a collection was awaited. This is a soft limit.
#[cfg(feature = "tokio")]
pub async fn pace() -> bool {
    let runtime = Runtime::global();
    if runtime.pending() >= runtime.config.pace_bytes {
        request(false).await;
        true
    } else {
        false
    }
}
