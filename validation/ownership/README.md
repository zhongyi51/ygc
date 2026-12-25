# Reproducing the shared heap and Tokio comparisons

> These scripts reproduce the published experiment. Pass `--rev "$rev"` as shown below so the source patches apply to the recorded revision. For workloads on the current checkout use the [current benchmark guide](../../benchmarks/README.md).

Run these tools at the repository root with a full git history. Python 3.12,
Linux x86-64 with taskset, a C compiler, tar and Rust 1.89.0 are sufficient
for the timings. CPU profiling also needs binutils. The Python programs use
the standard library. Leave assertions enabled.

```sh
dir="$PWD/target/ownership"
scripts=validation/ownership
results="$dir/results"
rev=$(python3 -c 'import json; print(json.load(open("docs/ownership-results/settings.json"))["build"]["variants"]["core"]["revision"])')
python3 "$scripts/build.py" --work "$dir" --rev "$rev" --sampler
python3 "$scripts/counters.py" build --work "$dir" --rev "$rev"
python3 "$scripts/isolate.py" build --work "$dir"
python3 "$scripts/pacing.py" build --work "$dir"
python3 "$scripts/packing.py" build --work "$dir"
python3 "$scripts/run.py" --work "$dir" --out "$dir/smoke" --quick --reps 1
python3 "$scripts/tables.py" analyze --out "$dir/smoke"
# Run without competing jobs. Select four allowed logical CPUs on the host.
python3 "$scripts/run.py" --work "$dir" --out "$results" --cpus 0-3 --reps 31
python3 "$scripts/tables.py" analyze --out "$results"
python3 "$scripts/tables.py" verify --out "$results"
python3 "$scripts/counters.py" collect --work "$dir" --out "$results"
python3 "$scripts/counters.py" verify --out "$results"
python3 "$scripts/isolate.py" collect --work "$dir" --out "$results"
python3 "$scripts/isolate.py" verify --out "$results"
python3 "$scripts/pacing.py" collect --work "$dir" --out "$results"
python3 "$scripts/pacing.py" verify --out "$results"
python3 "$scripts/packing.py" collect --work "$dir" --out "$results"
python3 "$scripts/packing.py" verify --out "$results"
python3 "$scripts/profile_cpu.py" collect --work "$dir" --out "$results" --cpus 0-3
python3 "$scripts/profile_cpu.py" verify --out "$results"
cargo run --locked --release --manifest-path shared/lab/Cargo.toml --example cooperation > "$results/cooperation.csv"
```

* Use `--resume` on build or run after an interruption. The build compares Rust
  inputs and executable hashes. The runner compares settings and skips complete
  repetitions only. Use a new work directory after changing local Cargo settings.
* For the main timing matrix alone, omit `--sampler` and the counters, isolate,
  pacing, packing, profiler and cooperation commands. Pass
  `--debug /usr/lib/debug` to the profiler with matching glibc build IDs
  for more detailed allocator names. To repeat the five short-period
  calibration profiles, copy `settings.json` to a separate output directory
  and run the profile collector there with `--short`.
* With the published CSV files alone, run
  `python3 validation/ownership/tables.py verify-tables --out docs/ownership-results`.
  This verifies the randomized matrix, checksums, allocation counts, sample sizes,
  statistics and intervals. With the complete data archive, `verify` also
  reconstructs the per-process files from the compressed observations.
  Use the same output directory for `counters.py verify`,
  `isolate.py verify-tables`, `pacing.py verify-tables` and
  `packing.py verify-tables`. With the archive also run `isolate.py verify`,
  `pacing.py verify`, `packing.py verify` and `profile_cpu.py verify`.
* All binaries come from temporary git exports. Experimental variants are local
  edits to the exports. No research-only APIs or flags are installed in ygc.
  The build aborts if a substitution point changes. The manifests record
  revision, Rust inputs, binaries, layout, machine, CPU mask and shuffle seed.
* Every variant has an isolated target directory to avoid accidental reuse
  of Cargo artifacts from older git exports. Identical executables in
  different variants fail the build and measurement checks.

## Interpreting the experiments

| Label | Experiment |
| --- | --- |
| base | Merged master, before the lock migration |
| parking | Only the parking_lot migration |
| core | Production shared heap with the ownership optimizations |
| escape | Core with the same logical work and a different representation at the caller |
| cell | Tokio RwLock for GcCell with synchronous borrowing |
| internal | Tokio Mutex, OnceCell and Notify on the shared collector path, keeping the original GcCell |
| both | cell and internal together |
| await | cell plus asynchronous acquisition at suspendable sites |
| both-await | await and internal together |
| fast-await | await with a try_read or try_write fast path |
| block | cell with block_in_place and Handle::block_on for contested locks on multi-thread runtimes |
| handoff | parking_lot with try_read or try_write and block_in_place on contention on multi-thread runtimes |
| padded | parking_lot with extra storage to match the size of a Tokio GcCell |
| outer | Only the 64 exchange slots move from a managed bank to application-owned parking_lot RwLocks |
| outer-await | Same external bank using Tokio RwLocks with asynchronous acquisition |

The two outer variants keep the library unchanged. In the hub workload, one
ordinary Arc takes ownership of the bank instead of one Gc. The cells on
all nodes still use the production GcCell. Both run the same number of
exchanges. In the convoy test the external RwLock protects one Gc directly.
The corresponding allocation checks deduct exactly one object. These
comparisons do not use a special root type or hide mutable managed edges.

Internal changes apply to the paths under test. The dedicated collector
remains an OS thread. The second marker mailbox is unused in these modes.
Tokio oneshot replies and runtime channels are present across versions.

Tokio blocking_read and blocking_write can panic on a runtime worker.
Synchronous experimental calls first try the lock, then poll the Tokio lock
future and park a thread on a private event using parking_lot. This can block
a worker and is only tested where the holder makes independent progress.
The experimental async methods use the same invalidation and guard constructors.
Await sites cover the frame closure, graph edge writes and shared slot exchange.
The code releases each guard before suspending. Recursive walks holding an
outer guard, constructors and final checks stay synchronous. GC scans always
use try_read. Neither a Drop call nor a synchronous Gc::new can yield to Tokio.

The padded control matches the measured inline sizes of the cells and example
objects. It does not force identical instructions, field ordering or cache traffic.
Thread handoff is only exercised on the multi-thread runtime. Its fallback can
still block a single-thread executor. Embedded LocalSets are outside this test.

## Internal lock experiments

The second series compares seven binaries, using the same compiled core
and internal controls from the first series. It has its own 21 paired
repetitions and eight workloads. Compare values only within that series.
See `isolate_edits.py` for each change.

| Label | Change |
| --- | --- |
| pool | Use the Tokio bridge on page bin locks alone |
| except-pool | Change other internal locks, keep the parking_lot bin locks |
| core-try | In core, on a busy bin allocate one fresh page instead of waiting to refill |
| internal-try | Identical refill change in internal |
| internal-spin | Try up to 16 extra times with a CPU spin hint before waiting on the internal Tokio mutex |

The two refill experiments keep all ownership transitions under the same
locks and never inspect a busy free list. They may allocate more pages.
The control for an `internal-*` change is internal. For other changes it
is core. The CSV files also give CPU, end-of-run drain time and peak RSS.

A separate events variant counts try_lock failures and the subset that
return Pending at least once while polling. A Pending is not proof of
an OS wait. Notification may arrive before parking. These counts include
the final forced collection. They exclude the user GcCell locks and the
private synchronization used by the bridge itself. The counters add work,
so the seven diagnostic runs per case are never used for timings.

## Scheduling and request admission

This series changes where waiting takes place. It compares background
collection and sliced old-generation work with and without `budgeted`.
That wrapper only checks pressure after a poll with allocations and
can wait for progress on a Tokio oneshot. The pressure threshold stays
at 4 MiB. The `multi` controls reuse the production core executable.
For service requests every variant uses the same build of the existing
`arrivals` lab feature. All workloads use the unmodified core library.

* There are 21 fresh, paired repetitions of the full matrix. Each timing
  has a separate warmup in the same process. The `rate` column is millions
  of steps per second in `multi` and requests per second otherwise.
* For requests, `service` offers 6,250/s, `half` offers 3,125/s. Both inject
  2,048 requests in bursts of 16. The per-request work is constant. The
  observed service p99 includes all admission and driver delay.
* `limit16` and `limit64` use a Tokio semaphore at ingress with ordinary
  background collection. `paced64` combines a 64-permit semaphore and
  `budgeted` with sliced collection. The producer remains open loop. No
  request is discarded or given a new timestamp at admission.
* `pace_requests` counts progress requests made to the collector including
  repeat waits. The older lab field `pace_calls` is for explicit calls to
  `pace()` only. `slices` counts the old-generation slices completed.
  For latency, memory and rate, the paired CSV compares each variant to
  the default and includes the other pairwise controls for combinations.

## Staging the initialized prefix

Worker profiles put many interpreter samples at the store instruction
in `Shard::pack`. A separate 21-round series checks whether making the
move a bulk operation helps. The control is the same core executable.
Both experiments use the byte counter under the staging lock only at a
full block. No new bytes can be published until the writer has rolled over
under that lock. A partially filled block still needs exact accounting.

* `extend` moves Options out individually through a sized iterator.
* `copy` keeps the same uniqueness invariant but stores slots in
  `UnsafeCell<MaybeUninit<Owner>>` and moves only the initialized unread
  prefix into a pre-reserved vector. A slot is never read twice. This
  experimental code is only applied in a separate git export.
* The launcher reports the direct child's minor and major page faults and
  context switches from wait4, including startup and warmup. These counters
  cover the whole process. They cannot tell which instruction faulted.

## Workloads and measurement boundaries

The runner reuses the repository's interpreter, graph walker, asynchronous
workload driver, integer reference implementation and Linux RSS helper.
It runs one process at a time. Each repetition shuffles the groups and the
variants within each group. Source code for the experimental transformations
is in `overlay.py`. The independent answer and exact allocation counts are
checked on every measured lab run. The direct control checks the answer
without installing statistics. The mutable shared graph also checks the
conservation sum, back edges and transfers between lanes. The cross-worker
interpreter checks the number of replies and actual changes of thread.

* **direct** runs the synchronous workloads via the concurrent feature with
  default configuration, no runtime and no collection history. **sync**
  enables the Tokio feature and GC diagnostics without starting an executor.
  One latency sample covers 256 VM calls or graph steps.
* **multi** uses 16 tasks on three workers. **local** uses the single-thread
  Tokio runtime with the **shared heap**. **paced** uses three workers with
  pacing and sliced old-generation work. A round covers 128 steps, the yield
  or mailbox round trip, requested pacing and rescheduling. A live Rust borrow
  spans suspension. An independent 200 µs heartbeat tracks executor delay.
* **service** injects 2,048 requests, 16 every 2.56 ms, without waiting for
  previous completions. A request runs 512 VM steps or 192 graph steps, with
  a 1 ms Tokio timer halfway through. The end-to-end latency starts at the
  intended arrival and includes the driver, queue, timer and resumption.
  The target arrival rate is 6,250 requests/s. **light** keeps
  arrival times, timer and request count fixed but reduces computation to
  128 VM steps or 48 graph steps. The timer control omits all managed work.
* **sharing** uses four scoped OS threads and a manual collection schedule.
  Each thread performs 2,048 batches of 256 clones and drops, either through
  borrows of a common handle or one padded allocation per worker.
* **ops** reports ns/operation from the existing primitive benchmark. A
  process reports the median time of seven groups of 262,144 operations.
* **convoy** holds an exclusive borrow on an external thread. After at least
  three of 16 reader tasks have entered, the driver enqueues an unrelated
  task and waits about a millisecond before releasing the lock. It records
  actual time until release, probe dispatch delay and last reader completion
  for 512 trials after warmup. The probe never uses the contested object.
  This intentionally stresses sustained blocking. Its frequency in an
  application depends on the workload.

The escape control keeps the same number of operations, warmup and answer.
In the VM, only one call in 16 stores an environment. Other calls use Rust
borrows. In graph, seven of eight new pairs remain temporary. They use two
stack rows with local indices and borrowed links into the persistent graph.
A pair stored into the graph is still allocated, using moves and avoiding
two redundant clone/drop pairs. Graph-hot retains every pair and benefits
only from the latter change. Hub uses write-once four-edge arrays for the
fixed topology, preserving all 64 mutable shared slots and two new nodes
per step. Its comparison therefore includes the removal of Vec buffers.

The separate cooperation example counts polls of a single future using
private, uncontended locks on each runtime. It uses no GC operations, I/O
or timers. It reports the range across 32 sequentially spawned tasks for
each configuration. Tokio can spend part of a task’s cooperative budget
on semaphore acquisition even when the permit is immediately available.
This mechanism and its budget are implementation details of the pinned
Tokio version.

## Statistics

Each process contributes one observation per metric. Throughput is logical
steps divided by measured wall time **including** the final forced drain.
Individual latency samples exclude the final forced collection. A p99 is
the nearest rank within that process. The tables give medians of these
per-process values. Each process has the same weight. The
`deadline_p99_us` column denotes the independent heartbeat except under
service and light, where it denotes the complete request. GC timings are elapsed
times that can overlap application work. GC history is capped at 8,192
events. The automatic p99 includes nonempty young and major reports in
that window. Its sample count is recorded separately. Blank entries mean
no such observations. A p99 based on fewer than 100 observations is a
maximum. For sliced collection a cycle spans multiple slices. These times
are not stop-the-world pauses. `end_mib` is the pool reservation at the end of mutator work and
`reserved_mib` is the reservation after draining. RSS is a process peak.

Percentage change is 100 × (median(trial) / median(control) − 1).
The reported 95% intervals use 5,000 percentile bootstrap resamples of
complete repetition IDs, with the same draw on both sides. These are
pointwise, exploratory intervals. Repeated workloads, CPU scheduling,
background load and multiple comparisons limit generalization. An interval
covering zero is inconclusive. No process is dropped for throttling or for
an unusual latency.

The counter binary has its own git export and its own nine repetitions per
workload. Its results are counts only. Each run checks the same answer and
reclaimed count as the core control. The closed percentage counts objects
retired in qualifying closed sets. The swapped percentage counts new owners
transferred by swapping the entire staging vector at the final handoff.
A refill can use a newly allocated page, one complete empty page or the
remaining holes in a partial page. Reuse is measured per refill, so a
one-slot refill weighs as much as a 64-slot refill.

CPU profiles are separate builds and runs. Linux thread CPU timers capture
instruction pointers on each worker, the collector and main, including
the final collection. The main series uses 11 different periods from 7,027 to 12,409 µs.
A separate calibration uses five from 1,319 to 2,549 µs.
Percentages are shares of observed samples for one role. Waiting on a
parked thread contributes no CPU samples. Inline stacks are attributed by heuristics. The
thread table reports timer overruns. The compressed symbol tables allow
offline verification without the original executable or system libraries.


The HTML report is fully local. The first command below needs full git
history to reapply all overlays and verify the exact Cargo and Rust input
hashes, including the original builder. It also checks the cooperative
budget control and both sets of CPU sample totals. The other commands
require just the checked-in tables and no timing runs.

```sh
python3 validation/ownership/check.py
python3 validation/ownership/report.py
python3 validation/ownership/report.py --check
node validation/ownership/test_report.js
```
