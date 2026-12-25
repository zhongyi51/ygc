# ygc 0.2.0 (unreleased)

- Select a thread-local heap by default or a process-wide, thread-safe heap with `concurrent`. The `tokio` feature enables the latter and async collection helpers.
- Use the same structural `Trace` derive for both heaps. Removed `Finalize`, the manual tracing macros and the finalizer phase from the main package. Put Rust destructors on opaque leaves.
- Retired the [0.1 compatibility crate](https://github.com/zhongyi51/ygc/tree/0f20bf1603bd947b7c0cbecd7330c916a6d35a2f/local) and the experimental `local-mark` helper. The two supported heaps share the derive machinery, borrow errors, opaque leaf type and serde implementation.
- Local configuration and counters are available without `unstable-config` or `unstable-stats`. Use `stats()` for all counters and `configure` for the incremental policy. Automatic nursery promotion is adaptive. Explicit object and time budgets remain available.
- `Gc<T>` requires sized values. Shared access reports `BorrowError` and `BorrowMutError`. Tokio pacing fields and counters are present only with `tokio`. See the [migration table](README.md#配置和迁移).
- Added a common API test suite, dual-backend consumer checks and a paired graph, interpreter and Tokio benchmark.

# ygc 0.1.0 (unreleased)

Forked from rust-gc 0.5.1 (MPL-2.0). Upstream history follows.

- Replaced the intrusive whole-heap list and recursive tracer with typed, non-moving pages, a remembered set, nursery collection and incremental old-generation marking.
- Preserved automatic roots and the Trace / Finalize derive interface. Derive macros resolve Cargo package aliases and support recursive generic handles.
- Added optional collection steps, phase metrics, targeted vector/array edits, and borrowed edge insertion. The serde feature now also supports GcCell.
- Reworked finalization, resurrection, projected borrow guards, panic recovery and over-aligned allocations. Added reachability-model tests and cross-runtime benchmarks.
- Requires Rust 1.89. Configuration thresholds now measure allocation since the last nursery cleanup. GcCell stores an extra owner pointer. Scope and trade-offs are documented in README.md.

## Changes since the first ygc prototype

- Incremental majors quarantine detached slots until their owner has run the last destructor. `collect_step` now reports completion after those drops. `force_collect` drains them before a fresh full traversal.
- Added `collect_step_for` and an optional automatic time target. Default automatic slices process 512 objects, with page rounding. Root snapshots, young collections and finalization can exceed the target.
- Skip proven empty finalization glue. Keep Rust drop glue intact. Track nursery cohorts and adapt promotion based on measured survival and writes. Known old-to-old edge writes avoid the remembered set.
- Link available pages in each pool to avoid growing a vector during sweep. Batch gray objects by page for wide root sets. Add optional concurrent marking of immutable integer graphs, with mutation checks and owner-side fallback. No user objects are sent to the worker.
- Added paired benchmarks and raw measurements covering stable syntax trees, changing graphs, old edge writes, short-lived survivors, GC entry times and batch latency.

## Inherited rust-gc changelog

# 0.4.0

Major changes:
 - [Remove usage of specialization in finalizers. Finalizers must be manually implemented now.](https://github.com/Manishearth/rust-gc/pull/129)
 - [New defaulted type parameter added to `GcCellRefMut`](https://github.com/Manishearth/rust-gc/pull/123)

Bugfixes:
 - [`Gc::from_raw`: Set the `Gc` as a root](https://github.com/Manishearth/rust-gc/pull/122)
 - [`GcCellRefMut::drop`: Unroot the right value after `GcCellRefMut::map`](https://github.com/Manishearth/rust-gc/pull/123)
 - [`Gc::from_raw`: Rely only on documented guarantees to compute layout](https://github.com/Manishearth/rust-gc/pull/125)

API updates:
 - [Remove `T: Trace` bound from `GcCellRef<T>](https://github.com/Manishearth/rust-gc/pull/118)
 - [Add `GcCellRef::clone`](https://github.com/Manishearth/rust-gc/pull/118)
 - [Allow `#[derive(Trace)]` for unsized types](https://github.com/Manishearth/rust-gc/pull/112)
 - [Add `Trace` for `Rc`](https://github.com/Manishearth/rust-gc/pull/106)
 - [Fix `ptr_eq()` on rooted and unrooted references](https://github.com/Manishearth/rust-gc/pull/108)

Nightly Rust update fixes:
 - [Update to new name of `auto_traits` feature](https://github.com/Manishearth/rust-gc/pull/111)
 - [Fix deprecated trait objec syntax warnings](https://github.com/Manishearth/rust-gc/pull/119)
 - [Remove use of `auto_traits`](https://github.com/Manishearth/rust-gc/pull/127)