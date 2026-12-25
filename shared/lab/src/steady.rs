//! Sustained load with one process and no explicit collection between windows.
//! Same Lane workloads as the timing study, but no retained latency vectors.
//! See tools/steady.py for independent checksum and allocation validation.
use api as heap;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Instant;

#[allow(dead_code)]
mod work;
use heap::{budgeted, collect_async, configure, stats, Config, Gc, Leaf, Schedule};
use work::{Lane, Shared, Transfers};

const LANES: u32 = 16;
const BATCH: u32 = 128;
static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Token(usize);
impl Drop for Token {
    fn drop(&mut self) {
        DROPS.fetch_add(1, SeqCst);
    }
}

async fn run_lane(name: String, lane_id: u32, steps: u32, shared: Shared) -> (u32, Transfers) {
    let mut lane = Lane::new(&name, lane_id, 1024, shared);
    let token = Gc::new(Leaf(Token(lane_id as usize)));
    for i in (0..steps).step_by(BATCH as usize) {
        lane.run(i, i + BATCH);
        let live = lane.borrow_value();
        tokio::task::yield_now().await;
        black_box(*live);
    }
    assert_eq!(token.0 .0, lane_id as usize);
    let transfers = std::mem::take(&mut lane.transfers);
    (lane.finish(), transfers)
}

fn memory() -> (u64, u64) {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |prefix| {
        text.lines()
            .find_map(|s| s.strip_prefix(prefix))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    (field("VmRSS:"), field("VmHWM:"))
}

#[cfg(all(feature = "trim", target_os = "linux", target_env = "gnu"))]
fn inspect_allocator() {
    // Only in the separate glibc diagnostic build. Read the mapping totals
    // rather than comparing approximate process-wide VmRSS counters.
    fn snapshot(label: &str) {
        let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
        let field = |key: &str| {
            text.lines()
                .find_map(|row| row.strip_prefix(key))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        // SAFETY: glibc 2.33+ returns process allocator statistics by value.
        let info = unsafe { libc::mallinfo2() };
        eprintln!(
            "{label} {} {} {} {} {} {}",
            field("Rss:"),
            field("Anonymous:"),
            info.arena,
            info.uordblks,
            info.fordblks,
            info.hblkhd
        );
    }
    snapshot("BEFORE");
    let start = Instant::now();
    // SAFETY: ask glibc to return free pages after all requests and the
    // explicit collection completed. Live allocations remain untouched.
    let result = unsafe { libc::malloc_trim(0) };
    let elapsed = start.elapsed();
    snapshot("AFTER");
    eprintln!("TRIM {result} {}", elapsed.as_nanos());
}

fn report(window: usize, drained: bool, start: Instant, sum: u32) {
    let s = stats();
    let (rss, peak) = memory();
    assert_eq!(s.drop_panics + s.quarantined, 0);
    assert_eq!(s.allocated, s.reclaimed + s.live as u64);
    assert_eq!(s.allocated_bytes, s.reclaimed_bytes + s.live_bytes as u64);
    let drops = DROPS.load(SeqCst);
    assert!(drops <= window * LANES as usize);
    if drained {
        assert_eq!(drops, window * LANES as usize);
        assert_eq!((s.live, s.pending_bytes, s.live_bytes), (0, 0, 0));
    }
    println!(
        "{window},{},{},{sum},{rss},{peak},{},{},{},{},{},{},{},{},{},{},{},{drops}",
        u8::from(drained),
        start.elapsed().as_micros(),
        s.allocated,
        s.reclaimed,
        s.live,
        s.live_bytes,
        s.pending_bytes,
        s.pool_reserved_bytes,
        s.cycles,
        s.major,
        s.old_only,
        s.slices,
        s.paced
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 3)]
async fn main() {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(args.len(), 5, "engine case windows ops_per_window");
    let name = &args[2];
    let windows = args[3].parse::<usize>().unwrap();
    let count = args[4].parse::<u32>().unwrap();
    assert!(windows > 0 && count > 0 && count % (LANES * BATCH) == 0);
    configure(Config {
        schedule: match args[1].as_str() {
            "paced-slice" => Schedule::Sliced,
            "budget" => Schedule::Background,
            "dual" => Schedule::Overlap,
            _ => panic!("invalid engine"),
        },
        ..Config::default()
    })
    .unwrap();
    println!("window,drained,elapsed_us,checksum,rss_kib,peak_kib,allocated,reclaimed,live,live_bytes,pending_bytes,pool_bytes,cycles,major,old_only,slices,paced,token_drops");
    let start = Instant::now();
    let shared = Shared::new(name);
    let steps = count / LANES;
    let mut reference = None;
    let mut total = Transfers::default();
    for window in 1..=windows {
        let mut tasks = Vec::new();
        for i in 0..LANES {
            tasks.push(tokio::spawn(budgeted(run_lane(
                name.clone(),
                i,
                steps,
                shared.clone(),
            ))));
        }
        let mut sum = 0u32;
        for handle in tasks {
            let (value, transfers) = handle.await.unwrap();
            total.add(transfers);
            sum = sum.rotate_left(5) ^ value;
        }
        assert_eq!(*reference.get_or_insert(sum), sum);
        report(window, false, start, sum);
    }
    // Keep the shared graph, including the 64 exchange slots, alive across
    // windows. Each overwritten item and each remaining slot contributes once.
    total.add(shared.finish());
    if name.starts_with("hub") {
        let n = u64::from(steps);
        let tasks = u64::from(LANES);
        let expected = n * tasks * (16384 + n - 1) + n * tasks * (tasks - 1) / 2 * 1_000_003;
        assert_eq!(total.sum, windows as u64 * expected);
        assert_eq!(total.pairs, windows as u64 * u64::from(count));
    }
    drop(shared);
    collect_async().await;
    report(windows, true, start, reference.unwrap());
    #[cfg(all(feature = "trim", target_os = "linux", target_env = "gnu"))]
    inspect_allocator();
}
