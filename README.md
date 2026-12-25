# ygc

Rust 的非移动垃圾收集器，适合循环图、闭包和逃逸的解释器环境。临时访问直接借用 `&T`，持久边用 `Gc<T>`，修改边用 `GcCell<T>`。句柄自动保活对象。基于 [rust-gc 0.5.1](https://github.com/Manishearth/rust-gc/tree/292287d0adc537832713dad68d2eb71ef4d2bdd2)，保留上游历史和 [MPL-2.0](LICENSE) 许可。开发版 0.2 需要 Rust 1.89+，尚未发布到 crates.io。

[共享堆与 Tokio 新实验](docs/ownership.zh-CN.md) · [两种模式实测](docs/features.zh-CN.md) · [解释器](examples/interpreter.rs) · [Tokio 通道](examples/tokio_graph.rs) · [共享堆算法](shared/docs/design.zh-CN.md) · [跨运行时与尾延迟实验](shared/docs/performance.zh-CN.md) · [线程本地算法](docs/design.md) · [验证与复测](docs/validation.md)

## 切换方式

在应用的 `Cargo.toml` 中通过 Git 引入。通过 Cargo 别名保留 `use gc::...`。也可改用 `ygc` 作为导入名。

```toml
[dependencies]
gc = { package = "ygc", git = "https://github.com/zhongyi51/ygc.git" }

[features]
concurrent = ["gc/concurrent"]
tokio = ["gc/tokio"]
```

本地开发时可以将 `git = "..."` 换成 `path = "../ygc"`。直接运行应用使用线程本地堆，`cargo run --features concurrent` 改用共享堆。也可以直接在依赖上写 `features = ["concurrent"]`。同一个可执行文件只编译一种 ygc 后端，按上面的别名可通过编译期常量 `gc::CONCURRENT` 读取所选模式。Cargo 会合并同一版本依赖的特性，任一依赖开启 `concurrent` 或 `tokio` 就会选择共享堆。建议由最终应用决定是否开启。

| 选择 | 适用情况 | 行为与约束 |
| --- | --- | --- |
| 默认 | 单线程解释器、每线程独立图、Tokio `LocalSet` | 每线程分代堆，增量老年代标记，节点可含线程专属数据。句柄不能跨线程。 |
| `concurrent` | 线程池或不同任务共享同一张图 | 进程内共享堆，默认后台标记及清扫。对象要求 `Send + Sync + 'static`。目标平台需有 64 位原子操作。 |
| `tokio` | 可迁移任务，还需要异步回收或限流 | 包含 `concurrent`，增加 `collect_async`、`pace`、`budgeted`。应用自行选择 Tokio 的运行时和宏。 |

```rust
use gc::{Gc, GcCell, Trace};

#[derive(Trace)]
struct Node {
    label: String,
    edges: GcCell<Vec<Gc<Node>>>,
}

fn first_len(node: &Node) -> usize {
    let edges = node.edges.borrow();
    let next: &Node = &edges[0];
    gc::force_collect(); // 仅用于演示借用可跨回收，正常遍历无需调用
    next.label.len()
}

fn main() {
    let a = Gc::new(Node { label: "a".into(), edges: GcCell::default() });
    let b = Gc::new(Node { label: "b".into(), edges: GcCell::default() });
    a.edges.push_ref(&b);
    b.edges.push_ref(&a);
    assert_eq!(first_len(&a), 1);
    drop((a, b));
    gc::force_collect();
}
```

## 共享堆与 Tokio

同步锁使用 `parking_lot`，共享模式下可追踪的写一次字段用 `ygc::OnceLock`。在 3 个 Tokio 工作线程上运行 16 个任务，相对迁移前的合并版本，优化内核使解释器吞吐提高 10.2%、复杂图提高 7.9%，每 128 步轮次的 p99 分别降低 12.4% 和 18.4%。共享图的 p99 降低 20.3%，吞吐方向不确定，峰值 RSS 从 20.7 升到 34.8 MiB。

逐个图节点换用 Tokio 锁会增加单元体积。对需要长时间等待的应用发布槽，异步等待能让无关任务继续运行。详见[31 轮实测与区间](docs/ownership.zh-CN.md)、[离线交互报告](docs/ownership.html)和[异步发布示例](examples/tokio_slots.rs)。

## 两种模式的历史对照

| 同步负载 | 本地 ms | 共享 ms | 共享 / 本地 | 本地 p99 µs | 共享 p99 µs |
|---|---:|---:|---:|---:|---:|
| 逐次分配的解释器 | 65.25 | 123.42 | 1.89× | 85.49 | 149.55 |
| 借用优先的解释器 | 22.63 | 26.50 | 1.17× | 25.13 | 29.59 |
| 每 8 步挂接新环 | 125.46 | 258.24 | 2.06× | 508.37 | 805.42 |
| 每步挂接新环 | 187.32 | 261.42 | 1.40× | 673.63 | 1226.21 |

以上是锁迁移前[只切换 `concurrent` 的 21 轮实验](docs/features.zh-CN.md)，一个业务线程，允许共享堆在其他 CPU 后台回收。每项取进程中位数，总时间含末次排空。p99 衡量每 256 次操作的业务批次。借用优先的实现只为每 16 次调用中的 1 次分配闭包环境，显著缩小了共享堆的额外开销。多线程 Tokio 的吞吐和尾延迟取决于工作线程数与对象能否分区，见[完整数据](docs/features.zh-CN.md#tokio)。

## 线程本地数据

默认模式下对象只需满足 `Trace + 'static`，无需 `Send` 或 `Sync`。下例可以直接在同一节点里使用 `Rc`、`RefCell` 和 `Cell`。普通数据的 `RefCell` 在回收时可以保持借用。

```rust
use gc::{Gc, GcCell, Trace};
use std::{cell::{Cell, RefCell}, rc::Rc};

#[derive(Trace)]
struct State {
    hits: Cell<usize>,
    log: Rc<RefCell<Vec<String>>>,
    next: GcCell<Option<Gc<State>>>,
}

fn main() {
    let state = Gc::new(State {
        hits: Cell::new(0),
        log: Rc::new(RefCell::new(Vec::new())),
        next: GcCell::default(),
    });
    state.next.set_edge(Some(&state));
    state.hits.set(1);
    state.log.borrow_mut().push("entered".into());
}
```

`Rc` 和 `RefCell` 仅对已知没有跟踪边的基础数据及其常用组合自动支持。自定义非线程安全资源可用 `Leaf<T>` 或 `#[trace(leaf)]`。含有 `Gc` 的边仍用 `GcCell` 修改，避免多个别名重复跟踪同一条边。上例有意不能切换到共享堆。

## 选择数据结构

- 对跨调用、跨任务或形成环的边保留句柄。遍历时使用 `&T` 和短期读守卫。修改单条边可用 `push_ref`、`set_edge`，避免在本地堆对整个邻接表做临时根转换。
- `GcCell` 的本地实现做动态借用检查，共享实现用 `parking_lot::RwLock`。并发端的冲突借用可能阻塞，包括同线程重入。需要快速失败时使用 `try_borrow`、`try_borrow_mut`。先释放守卫再 `.await`，也避免持锁递归。共享堆的一次写入边用 `ygc::OnceLock<Gc<T>>`。原先使用标准库同名类型的代码需要调整导入。两种后端通用的可写边用 `GcCell<Option<Gc<T>>>`。
- 如果需要异步等待整个图被替换，可以在应用层用 `Arc<tokio::sync::RwLock<Gc<T>>>` 保存当前版本。取出一个句柄快照，释放锁后再挂起。图内部的可变边仍由 `GcCell` 跟踪。[可运行示例](examples/tokio_slots.rs) 在单线程执行器上验证旧图的存活与回收。
- 同一套 `#[derive(Trace)]` 检查拥有的字段，不允许跳过单个字段或为跟踪边的类型编写自定义 `Drop`。文件、缓存等独立资源使用 `Leaf<T>` 或整类型 `#[trace(leaf)]`，可实现 Rust `Drop`。隐藏的 `Gc` 仍算外部根，可能让环一直存活。共享堆即使对不透明资源也强制 `Send + Sync`。
- 析构发生的时间没有保证，共享堆可能在回收线程上析构。不要在析构器中重新进入收集器。对必须及时关闭的资源，显式关闭或交给普通 Rust 所有权。
- `force_collect()`、`collect_young()` 在两个后端都同步返回 `()`。共享堆有并行写入时可能需要后续轮次才能回收全部垃圾。`stats().last` 和 `history()` 提供共享堆报告。

## 配置和迁移

`derive` 默认开启。关闭默认特性后仍可用内建类型，默认线程本地运行时只依赖标准库。两种模式都支持 `serde`，按值编解码，不保存身份和环。`profile` 只为本地堆增加计时字段和时钟采样。

本地堆可用 `configure(|cfg| cfg.threshold = 256 * 1024)` 调整当前线程的策略。共享堆在首次使用前调用 `configure(Config { .. })` 选择整个进程的策略，默认 `Background`。简单地通过 `tokio::spawn` 传递句柄只需 `concurrent`。低延迟异步场景可以对照 `Sliced` 和任务限流，详见[共享堆说明](shared/README.md)。

开发版已精简以下入口。常用的 `Gc::new`、`GcCell`、`#[derive(Trace)]` 和自动保活方式不变。

| 旧用法 | 现在的用法 |
| --- | --- |
| `unstable-config`、`unstable-stats` | 从 Cargo 特性中删去。本地堆默认提供 `configure` 和 `stats` |
| `metrics()`、`GcMetrics` | 读取 `stats()` 返回的 `GcStats`，计时字段需要 `profile` |
| `set_incremental(false)` | `configure(|c| c.incremental = false)` |
| `NurseryPolicy`、`set_nursery_policy`、`set_slice_target` | 自动调度使用自适应晋升和固定对象预算。应用可用 `collect_step(n)` 或 `collect_step_for(duration)` 主动推进 |
| `local-mark`、`set_concurrent_marking` | 线程本地堆在所属线程执行回收。要共享对象或后台回收时，按上表评估 `concurrent` 的线程约束 |
| `Gc<T: ?Sized>`、`WouldBlock` | `Gc<T>` 使用定长的 `T`。`try_borrow` 和 `try_borrow_mut` 的错误类型分别为 `BorrowError` 和 `BorrowMutError` |
| `Config::pace_bytes`、`Config::pace_wake_limit`、`Stats::paced` | 和 `pace` 一起由 `tokio` 特性提供 |

0.1 用户需去掉 `Finalize` 派生，逐一检查回调、手写跟踪和析构。仍需旧语义的项目可从[清理前的提交](https://github.com/zhongyi51/ygc/tree/0f20bf1603bd947b7c0cbecd7330c916a6d35a2f/local)单独检出 `ygc-local`。该包的 `concurrent` 表示线程本地辅助标记。不同堆的句柄和裸指针不能互转。

## 本地验证

```sh
cargo test --locked
cargo test --locked --features concurrent
cargo test --locked --features tokio,serde
cargo run --locked --example interpreter
cargo run --locked --example interpreter --features concurrent
cargo run --locked --example tokio_graph --features tokio
cargo run --locked --example tokio_slots --features tokio
```

`validation/check.sh` 分开验证两套堆、宏别名和独立共享包。`validation/miri.sh` 需要带 Miri 和 rust-src 的 nightly。详见[验证与复测](docs/validation.md)。
