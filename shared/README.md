# ygc-shared

给跨线程的 Rust 循环对象图使用的实验性收集器。句柄可以移入 `tokio::spawn`、有界通道和暂停的 Future。普通读取只借用 `&T`，无需登记根，也不需要在 `.await` 前后通知收集器。

这是独立的 Cargo 工作区，包名 `ygc-shared`，版本 `0.2.0`。最低 Rust 1.89，依赖具有 64 位原子的目标平台。尚未发布到 crates.io。推荐新项目直接依赖父目录的 [ygc](../README.md)，用 `concurrent` 或 `tokio` 选择这里的引擎。本文保留直接使用 `ygc-shared` 的独立接口。

[实测和选型](docs/performance.zh-CN.md) · [离线交互报告](docs/performance.html) · [算法与边界](docs/design.zh-CN.md) · [正确性验证](docs/validation.zh-CN.md) · [复现实验](lab/README.md) · [可运行示例](examples/async_graph.rs)

## 引入

应用在相邻目录时可以保留原来的 `use gc::...` 导入名。下例的路径指向这个目录。

```toml
[dependencies]
gc = { package = "ygc-shared", path = "../ygc/shared", features = ["tokio"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync"] }
```

```rust
use gc::{budgeted, collect_async, configure, Config, Gc, GcCell, Schedule, Trace};

#[derive(Trace)]
struct Node {
    name: String,
    edges: GcCell<Vec<Gc<Node>>>,
}

#[tokio::main(worker_threads = 3)]
async fn main() {
    configure(Config { schedule: Schedule::Sliced, ..Config::default() }).unwrap();
    let x = Gc::new(Node { name: "root".into(), edges: GcCell::default() });
    x.edges.push_ref(&x);

    let n = tokio::spawn(budgeted(async move {
        let next = { x.edges.borrow()[0].clone() };
        let name: &str = &next.name;
        tokio::task::yield_now().await;
        name.len()
    })).await.unwrap();
    assert_eq!(n, 4);

    // 批次或服务结束时如需等候一次全量回收，可以使用这个接口。
    collect_async().await;
}
```

运行 `cargo run --locked --features tokio --example async_graph` 可以看到两个任务通过有界通道传递 128 对带环节点的例子。[栈借用与逃逸闭包](examples/borrowed_vm.rs) 用 `cargo run --locked --example borrowed_vm` 运行，展示 4,096 次调用只捕获 256 个闭包的方式。默认特性只有派生宏。同步应用可以省略 Tokio。共享堆使用 `parking_lot` 的互斥锁、读写锁、条件变量和一次初始化。关闭默认特性后也保留这个依赖。

[有界请求处理](examples/bounded_service.rs) 可以用 `cargo run --locked --features tokio --example bounded_service` 运行。它将入口队列、同时在途的请求数和回收器积压分开控制，验证 4,096 份响应以及带环的最近请求缓存。

## 迁移取舍

| 原来的用法 | 共享版 |
| --- | --- |
| `#[derive(Trace, Finalize)]` | 改为 `#[derive(Trace)]`，删除终结回调 |
| `Gc::new`、`clone`、`&*x`、`Gc::ptr_eq` | 同样使用，分配必须满足 `Trace + Send + Sync + 'static` |
| `GcCell` 读写、投影、拆分读借用 | 仍有 `borrow`、`borrow_mut`、`try_*`、`map`、`filter_map`、`map_split` 等入口。冲突时普通借用会阻塞 |
| 初始化一次的闭包回边或邻接表 | 使用本库的 `OnceLock<Gc<Node>>` 或 `OnceLock<[Gc<Node>; 4]>` |
| 可反复改写的边 | 使用 `GcCell`。固定度图优先考虑内联数组，热点计数用原子类型 |
| 自定义 `Trace` 或忽略部分字段 | 安全接口只支持结构化派生和库内实现。没有逐字段跳过功能 |
| 普通 Rust 资源的 `Drop` | 把资源放进 `Leaf<Resource>`，或给资源类型整体加 `#[trace(leaf)]`。资源持有的 GC 句柄算外部根，可能保住整个环 |

标准版 `Gc<T>` 和 `Option<Gc<T>>` 都是单指针大小。`serde` 特性支持按值序列化和反序列化，不保存对象身份和环。托管值需要定长，两个堆的裸指针不能互转。

## Tokio 使用习惯

- 局部解释器帧、字节码、临时遍历状态使用栈和 `&T`。只在逃逸、缓存或移交所有权时保存 `Gc`。移动句柄本身无需修改引用计数。
- 普通 `&T` 可以在其所有者仍存活时跨过 `.await`。用花括号限定同步读写守卫的生命周期。等待同一单元的写锁时嵌套读也可能死锁。争用严重时用 `try_borrow*`、缩短临界区或以消息分拆所有权。
- `budgeted(future)` 在前一次轮询分配过对象时，于下次轮询前检查积压。也可以只在批次交界处执行 `pace().await`。它们不抢占单次长轮询，也不保证硬性内存上限。一次轮询就完成的任务需要在入口或外层生产者控制并发。
- `pace_bytes`、`pace_wake_limit` 和统计字段 `paced` 仅在启用 `tokio` 时提供。同时有很多任务在等待进展时，`pace_wake_limit` 默认取 16，按积压程度分批通知。需要限制服务并发时，可以在创建任务之前获取 Tokio 信号量许可。轻量请求不一定受益于这个限制，应把入口排队算进响应时间。
- 进程默认启动一个按需创建的后台线程。需要控制老年代带来的等待时，先试 `Schedule::Sliced` 和 `budgeted`。双线程 `Overlap` 需要额外 CPU。能按线程分堆的场景，保留 `LocalSet` 加线程本地版的选择。
- 运行时全进程共享。若要修改策略，请在第一次调用前配置一次。任务取消会正常释放它持有的句柄，已经入队的回收仍会完成。不要在每次请求末尾强制全量回收。
- 自动清扫时，资源析构可能发生在没有 Tokio 上下文的工作线程。资源必须能在那里释放，避免等待回收器、依赖其他析构的顺序或执行耗时 I/O。需要确定顺序或异步关闭的资源应由应用显式管理。

## 运行时接口

| 入口 | 行为 |
| --- | --- |
| `configure(Config)` | 首次使用前选择一次策略，重复安装或零阈值返回错误 |
| `stats()` / `history()` | 累计观测和按完成次序记录的环形历史，历史默认关闭 |
| `force_collect()` | 在调用线程上同步全量回收，会先合并未完成的老年代工作 |
| `collect_young()` | 同步检查待处理的新对象，不主动扫描整个老年代 |
| `collect_async().await` | 向独立工作线程请求全量回收，多个请求可合并，需 `tokio` 特性 |
| `pace().await` / `budgeted(future)` | 在分配压力大时等待回收进展，需 `tokio` 特性 |

回收依分配量推进，进程退出前不会自动等待所有析构完成。切断环之后如果不再分配，可以主动请求一次全量回收。并发改写、被占用的单元和资源内部隐藏的引用都可能延长存活时间。析构异常有单独计数，未能完成销毁的槽位会被隔离。更多限制见[设计说明](docs/design.zh-CN.md)。
