//! Publication and scheduling. Fast allocation publishes an initialized prefix.
//! One serialized marker per cohort, no rendezvous of mutators and no scan
//! of native stacks, thread locals, async frames or runtime queues.
use crate::collector::{Generation, Heap, Report, Slicing};
use crate::pool;
use crate::raw::Owner;
mod publish;
use crate::{mailbox, OnceLock};
use parking_lot::{Condvar, Mutex, Once};
pub(crate) use publish::publish;
use publish::Shard;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

const SHARDS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Schedule {
    /// Coalesced requests to one dedicated, lazily started OS thread.
    #[default]
    Background,
    /// Run old-generation work on a second OS thread while nursery
    /// marking and sweeping continues. A synchronous full pass joins both.
    Overlap,
    /// One dedicated thread interleaves resumable old-generation
    /// slices with nursery work. It wakes nursery waiters between slices.
    Sliced,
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
    /// Maximum new records examined in an automatic background pass.
    /// A full pass can additionally examine the entire old generation.
    pub batch_objects: usize,
    /// Rows processed in one phase of a sliced old-generation scan.
    /// This is not a bound on the cost of a row or a user destructor.
    pub old_slice_objects: usize,
    /// Minimum heap growth before scheduling an automatic full scan.
    pub min_old_growth: usize,
    /// Pending allocation bytes above which async pacing waits for a cycle.
    pub pace_bytes: usize,
    /// Number of paced tasks to notify together under sustained pressure.
    /// A small queue or low debt still releases everyone. Use usize::MAX
    /// to broadcast every completion. This never limits full requests.
    pub pace_wake_limit: usize,
    /// Number of recent reports to retain. Zero disables the ring.
    pub history: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schedule: Schedule::Background,
            nursery_bytes: 256 * 1024,
            batch_objects: 8192,
            old_slice_objects: 8192,
            min_old_growth: 4 * 1024 * 1024,
            pace_bytes: 4 * 1024 * 1024,
            pace_wake_limit: 16,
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
    pub old_only: u64,
    pub slices: u64,
    pub max_slice: Duration,
    pub allocated: u64,
    pub allocated_bytes: u64,
    pub reclaimed: u64,
    pub reclaimed_bytes: u64,
    pub drop_panics: u64,
    pub quarantined: u64,
    pub quarantined_bytes: u64,
    pub examined: u64,
    pub edges: u64,
    pub busy: u64,
    pub invalidations: u64,
    pub added: u64,
    pub live: usize,
    pub live_bytes: usize,
    pub pending_bytes: usize,
    pub pool_reserved_bytes: usize,
    pub pages_created: usize,
    pub paced: usize,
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
struct State {
    heap: Heap,
    spare: Vec<Owner>,
    staged: Vec<Owner>,
    staged_bytes: usize,
    secondary: Option<Secondary>,
    slicing: Option<Box<Slicing>>,
}

#[derive(Default)]
struct Batch {
    pending: bool,
    full: bool,
    #[cfg(feature = "tokio")]
    waiters: Vec<tokio::sync::oneshot::Sender<Report>>,
    #[cfg(feature = "tokio")]
    progress: VecDeque<tokio::sync::oneshot::Sender<Report>>,
}

impl Batch {
    fn has_progress(&self) -> bool {
        #[cfg(feature = "tokio")]
        {
            !self.progress.is_empty()
        }
        #[cfg(not(feature = "tokio"))]
        {
            false
        }
    }

    // Full requests arriving after this point require another snapshot.
    // Progress waiters only need a completion and stay in one FIFO.
    fn start(&mut self) -> Self {
        #[cfg(feature = "tokio")]
        let progress = std::mem::take(&mut self.progress);
        let current = std::mem::take(self);
        #[cfg(feature = "tokio")]
        {
            self.progress = progress;
        }
        current
    }
}

struct Runtime {
    config: Config,
    shards: [Shard; SHARDS + 1],
    heap: Mutex<State>,
    metrics: Mutex<Metrics>,
    batch: Mutex<Batch>,
    worker: Once,
    wake: Condvar,
    in_flight: AtomicUsize,
}

static GLOBAL: OnceLock<Runtime> = OnceLock::new();

static PACED: AtomicUsize = AtomicUsize::new(0);
thread_local! {

    #[cfg(feature="tokio")]
    static ACTIVITY:Cell<u64>=const{Cell::new(0)};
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
            worker: Once::new(),
            wake: Condvar::new(),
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
            .map(Shard::pending)
            .fold(0usize, usize::saturating_add)
            .saturating_add(self.in_flight.load(Relaxed))
    }

    #[cold]
    fn notify(&'static self) {
        self.worker.call_once_force(|_| {
            thread::Builder::new()
                .name("ygc-collector".to_owned())
                .spawn(move || self.run())
                .expect("failed to start ygc worker");
        });
        self.wake.notify_one();
    }

    fn run(&'static self) {
        let mut old_active = false;
        loop {
            let batch = {
                let mut pending = self.batch.lock();
                if !pending.pending && !pending.has_progress() {
                    if old_active {
                        drop(pending);
                        old_active = self.advance_old(false);
                    } else {
                        // Test the same predicate under the mutex used by
                        // publishers. A notify before wait cannot be lost.
                        self.wake.wait(&mut pending);
                    }
                    continue;
                }
                pending.start()
            };
            let report = self.collect(batch.full.then_some(true));
            #[cfg(feature = "tokio")]
            let progress = self.take_progress();
            #[cfg(feature = "tokio")]
            for waiter in batch.waiters.into_iter().chain(progress) {
                // A custom user waker may panic. Do not lose the GC worker.
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = waiter.send(report);
                })) {
                    crate::collector::discard_panic(payload);
                }
            }
            #[cfg(not(feature = "tokio"))]
            let _ = report;
            if self.config.schedule == Schedule::Sliced {
                old_active = self.advance_old(!batch.full);
            }
        }
    }

    #[cfg(feature = "tokio")]
    fn take_progress(&self) -> VecDeque<tokio::sync::oneshot::Sender<Report>> {
        let mut pending = self.batch.lock();
        let queue = &mut pending.progress;
        let limit = self.config.pace_wake_limit;
        if queue.len() <= limit {
            return std::mem::take(queue);
        }
        // Under heavy load, waking every parked task on every nursery
        // slice can result in thousands of redundant polls. Leave the
        // rest in FIFO order. A nonempty queue keeps the worker running.
        let debt = self.pending();
        if debt < self.config.pace_bytes {
            return std::mem::take(queue);
        }
        // Above the second threshold a consumer is likely to park again.
        // Let the oldest waiter recheck real debt, also advancing the
        // queue through cancelled waiters even under continuous load.
        let wake = if debt >= self.config.pace_bytes.saturating_mul(2) {
            1
        } else {
            limit
        };
        queue.drain(..wake).collect()
    }

    // Called after notifying young-generation waiters, or in idle time.
    // An explicit full pass may finish our pending cycle between calls.
    fn advance_old(&self, may_start: bool) -> bool {
        let _scope = Scope::enter();
        let mut state = self.heap.lock();
        let State { heap, slicing, .. } = &mut *state;
        if may_start && heap.due(self.config.min_old_growth) {
            let worker = slicing.get_or_insert_with(Box::default);
            if !worker.active() {
                worker.start(heap.detach());
            }
        }
        let Some(worker) = slicing.as_mut().filter(|w| w.active()) else {
            return false;
        };
        if let Some((generation, report)) = worker.advance(self.config.old_slice_objects) {
            self.record(report);
            heap.merge(generation);
            return false;
        }
        true
    }

    #[cold]
    fn automatic(&'static self) {
        match self.config.schedule {
            Schedule::Background | Schedule::Overlap | Schedule::Sliced => {
                let mut batch = self.batch.lock();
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
        let mut state = self.heap.lock();
        let State {
            heap,
            spare,
            staged,
            staged_bytes,
            secondary,
            slicing,
        } = &mut *state;
        if explicit == Some(true) {
            if let Some(worker) = slicing.as_mut().filter(|w| w.active()) {
                loop {
                    if let Some((generation, report)) =
                        worker.advance(self.config.old_slice_objects)
                    {
                        self.record(report);
                        heap.merge(generation);
                        break;
                    }
                }
            }
        }
        let start = Instant::now();
        let bounded = explicit.is_none()
            && matches!(
                self.config.schedule,
                Schedule::Background | Schedule::Overlap | Schedule::Sliced
            );
        let overlap = bounded && self.config.schedule == Schedule::Overlap;
        if let Some(worker) = secondary {
            worker.rejoin(heap, !overlap);
        }
        if overlap && heap.due(self.config.min_old_growth) {
            let worker = secondary.get_or_insert_with(Secondary::start);
            if !worker.running {
                worker.launch(heap.detach());
            }
        }
        // Finish the entire previous snapshot before taking another one.
        // Each remaining handle in staged is an outside root for this pass.
        if staged.is_empty() || !bounded {
            for shard in &self.shards {
                if !shard.drain(spare, staged_bytes, &self.in_flight) {
                    continue;
                }
                if staged.is_empty() {
                    std::mem::swap(staged, spare);
                } else {
                    staged.append(spare);
                }
            }
        }
        self.in_flight.store(*staged_bytes, Relaxed);
        let mut credit = slicing.as_mut().filter(|w| bounded && w.active());
        let batch_objects = credit.as_mut().map_or(self.config.batch_objects, |w| {
            w.grant(self.config.old_slice_objects, self.config.batch_objects)
        });
        let bytes = if bounded && staged.len() > batch_objects {
            let from = staged.len() - batch_objects;
            heap.new.extend(staged.drain(from..));
            heap.new.iter().map(Owner::bytes).sum()
        } else {
            std::mem::swap(&mut heap.new, staged);
            *staged_bytes
        };
        *staged_bytes -= bytes;
        let drained = heap.new.len();
        let mut report = Report {
            explicit: explicit.is_some(),
            new_bytes: bytes,
            new_objects: drained,
            drain: start.elapsed(),
            ..Report::default()
        };
        let kind = if overlap || (bounded && self.config.schedule == Schedule::Sliced) {
            Some(false)
        } else {
            explicit
        };
        heap.collect(kind, self.config.min_old_growth, bytes, &mut report);
        if let Some(worker) = credit {
            worker.charge(report.retained);
        }
        if explicit == Some(true) {
            if spare.capacity() > 65536 {
                *spare = Vec::new();
            }
            if staged.capacity() > 65536 {
                *staged = Vec::new();
            }
        }
        report.total = start.elapsed();
        self.in_flight.store(*staged_bytes, Relaxed);
        // A threshold crossing while working on an older snapshot may
        // already have been coalesced. Do not strand a full shard.
        if bounded
            && (!staged.is_empty()
                || self
                    .shards
                    .iter()
                    .any(|s| s.pending() >= self.config.nursery_bytes))
        {
            self.batch.lock().pending = true;
        }
        self.record(report)
    }

    fn record(&self, mut report: Report) -> Report {
        let (drained, bytes) = (report.new_objects, report.new_bytes);
        let mut metrics = self.metrics.lock();
        let s = &mut metrics.stats;
        s.cycles += 1;
        report.sequence = s.cycles;
        s.major += u64::from(report.full);
        s.old_only += u64::from(report.old_only);
        s.slices += report.slices as u64;
        s.max_slice = s.max_slice.max(report.max_slice);
        s.allocated += drained as u64;
        s.allocated_bytes += bytes as u64;
        s.reclaimed += report.reclaimed as u64;
        s.reclaimed_bytes += report.reclaimed_bytes as u64;
        s.drop_panics += report.drop_panics as u64;
        s.quarantined += report.quarantined as u64;
        s.quarantined_bytes += report.quarantined_bytes as u64;
        s.examined += report.examined as u64;
        s.edges += report.edges as u64;
        s.busy += report.busy as u64;
        s.invalidations += report.invalidations as u64;
        s.added += report.added as u64;
        // Each cohort is charged exactly once before it can be detached.
        s.live = s.live + drained - report.reclaimed - report.quarantined;
        s.live_bytes = s.live_bytes + bytes - report.reclaimed_bytes - report.quarantined_bytes;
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

// Exactly one old cohort can be detached at a time. Only the primary
// collector holds an endpoint to submit it. A forced pass takes the same
// heap lock and rejoins a pending result before sampling the whole heap.
struct Secondary {
    tx: mailbox::Sender<Generation>,
    ready: mailbox::Receiver<Generation>,
    running: bool,
}
impl Secondary {
    fn start() -> Self {
        let (tx, rx) = mailbox::channel();
        let (done, ready) = mailbox::channel();
        thread::Builder::new()
            .name("ygc-old".into())
            .spawn(move || {
                let mut old = Heap::default();
                while let Ok(generation) = rx.recv() {
                    let _scope = Scope::enter();
                    let (survivors, report) = old.old_pass(generation);
                    Runtime::global().record(report);
                    if done.send(survivors).is_err() {
                        return;
                    }
                }
            })
            .expect("failed to start ygc old-generation worker");
        Self {
            tx,
            ready,
            running: false,
        }
    }
    fn launch(&mut self, generation: Generation) {
        debug_assert!(!self.running);
        self.tx.send(generation).expect("old worker stopped");
        self.running = true;
    }
    fn rejoin(&mut self, heap: &mut Heap, wait: bool) {
        if self.running {
            let result = if wait {
                self.ready.recv().expect("old worker stopped")
            } else {
                match self.ready.try_recv() {
                    Ok(result) => result,
                    Err(mailbox::TryRecvError::Empty) => return,
                    Err(mailbox::TryRecvError::Disconnected) => panic!("old worker stopped"),
                }
            };
            heap.merge(result);
            self.running = false;
        }
    }
}

/// Install a process-wide configuration before the first use. Returns
/// the requested config on a late call or a zero collection threshold.
pub fn configure(config: Config) -> Result<(), Config> {
    if config.batch_objects == 0
        || config.old_slice_objects == 0
        || config.nursery_bytes == 0
        || config.min_old_growth == 0
        || config.pace_bytes == 0
        || config.pace_wake_limit == 0
    {
        return Err(config);
    }
    GLOBAL.set(Runtime::new(config)).map_err(|_| config)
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
    let mut s = runtime.metrics.lock().stats;
    s.pending_bytes = runtime.pending();
    s.paced = PACED.load(Relaxed);
    (s.pool_reserved_bytes, s.pages_created) = pool::usage();
    s
}

/// Most recent reports in completion order. Enable with [Config::history].
pub fn history() -> Vec<Report> {
    Runtime::global()
        .metrics
        .lock()
        .history
        .iter()
        .copied()
        .collect()
}

#[cfg(feature = "tokio")]
fn request(full: bool) -> tokio::sync::oneshot::Receiver<Report> {
    assert!(
        !COLLECTING.get(),
        "cannot collect from an object's destructor"
    );
    let runtime = Runtime::global();
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut batch = runtime.batch.lock();
        if full {
            batch.full = true;
            batch.pending = true;
            batch.waiters.push(tx);
        } else {
            PACED.fetch_add(1, Relaxed);
            batch.progress.push_back(tx);
        }
    }
    runtime.notify();
    rx
}

/// Ask the dedicated worker for a full collection. Pending requests can
/// share a pass. Cancelling the future never interrupts that pass.
#[cfg(feature = "tokio")]
pub async fn collect_async() -> Report {
    request(true).await.expect("ygc worker stopped")
}

/// Cooperatively wait for the collector if the nursery backlog exceeds
/// [Config::pace_bytes]. Call at natural async boundaries, without guards.
/// Returns whether a collection was awaited. This is a soft limit.
#[cfg(feature = "tokio")]
pub async fn pace() -> bool {
    let runtime = Runtime::global();
    if runtime.pending() >= runtime.config.pace_bytes {
        loop {
            request(false).await.expect("ygc worker stopped");
            if runtime.pending() < runtime.config.pace_bytes.saturating_mul(2) {
                break;
            }
        }
        true
    } else {
        false
    }
}

/// Pace a future at poll boundaries, and only if its preceding poll made
/// allocations. This can be passed directly to tokio::spawn. It never
/// interrupts a running poll or creates a separate application task.
/// Avoid holding locks or resources needed by destructors across suspension.
#[cfg(feature = "tokio")]
pub async fn budgeted<F: std::future::Future>(future: F) -> F::Output {
    use std::future::{poll_fn, Future};
    use std::pin::{pin, Pin};
    use std::task::Poll;
    let mut inner = pin!(future);
    let mut active = false;
    let mut waiter = None;
    poll_fn(move |cx| {
        if active {
            active = false;
            let rt = Runtime::global();
            if rt.pending() >= rt.config.pace_bytes {
                waiter = Some(request(false));
            }
        }
        while let Some(rx) = waiter.as_mut() {
            match Pin::new(rx).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => {
                    result.expect("ygc worker stopped");
                }
            }
            let rt = Runtime::global();
            // With a large herd, a single completion may release more
            // potential publishers than fit into one work slice.
            waiter =
                (rt.pending() >= rt.config.pace_bytes.saturating_mul(2)).then(|| request(false));
        }
        let before = ACTIVITY.get();
        let poll = inner.as_mut().poll(cx);
        active = before != ACTIVITY.get();
        poll
    })
    .await
}
