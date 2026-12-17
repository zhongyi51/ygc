# ygc

给 Rust 循环对象图用的线程本地、非移动、分代垃圾收集器。沿用
[rust-gc 0.5.1](https://github.com/Manishearth/rust-gc/tree/292287d0adc537832713dad68d2eb71ef4d2bdd2)
的 `Gc<T>`、`GcCell<T>`、`Trace` 与 `Finalize`，保留 MPL-2.0 许可和上游提交历史。
当前为本地开发版 `0.1.0`，未发布到 crates.io。运行时默认无第三方依赖，最低 Rust 1.89。

[设计与安全边界](docs/design.md) · [最新实测](docs/evolution.zh-CN.md) · [暂停与应用延迟](docs/evolution.html) · [首版报告](docs/performance.zh-CN.md) · [首版图表](docs/profiling.html) · [复现基准](benchmarks/README.md) · [验证记录](docs/validation.md) · [解释器示例](examples/interpreter.rs)

需要把循环对象图传给 `tokio::spawn` 或跨线程通道时，可以使用独立实验版 [ygc-shared](shared/README.md)。共享版要求 `Send + Sync`，移除了 `Finalize`，提供并发回收和可选的任务限流。[查看图、解释器和 Tokio 对照实验](shared/docs/performance.zh-CN.md)。

## 引入

在相邻项目里使用本地路径。已有代码用 `use gc::{Gc, Trace, ...}` 时可以保留导入名。

```toml
[dependencies]
gc = { package = "ygc", path = "../ygc", features = ["derive"] }
```

新项目也可以把左边的 `gc` 换成 `ygc`，再从 `ygc` 导入。派生宏解析 Cargo 别名。
直接依赖旧 `gc_derive` 的项目需改用这里重导出的宏，或把该包替换为 `ygc_derive`。
`gc::Gc<T>` 和 `ygc::Gc<T>` 来自两个独立运行时，不能混用或互转裸指针。

```rust
use gc::{Finalize, Gc, GcCell, Trace};

#[derive(Trace, Finalize)]
struct Node {
    label: String,
    links: GcCell<Vec<Gc<Node>>>,
}

fn visit(node: &Node) -> usize {
    let links = node.links.borrow();
    let next: &Node = &links[0];
    gc::force_collect(); // 演示借用可以跨过回收。正常遍历可省略
    next.label.len()
}

fn main() {
    let a = Gc::new(Node { label: "a".into(), links: GcCell::default() });
    let b = Gc::new(Node { label: "b".into(), links: GcCell::default() });
    a.links.borrow_mut().push(b.clone()); // 继续使用原有接口
    b.links.push_ref(&a);                 // 也可直接从借用复制一条边
    assert_eq!(visit(&a), 1);
    drop((a, b));
    gc::force_collect();                   // 现在可以收掉整个环
}
```

## 用法选择

- 临时值照常放在栈上。遍历和多层函数调用接收 `&Node` 或 `&[Op]`，不需要复制拥有所有权的句柄。持有指向容器内部的引用时保留其读取守卫。
- 对确实会逃逸、共享且可能成环的对象使用 `Gc<T>`。外部句柄自动计入根，托管对象中的句柄由 `Trace` 遍历。只在需要另一份所有权时调用 `clone()`。普通路径无需手动登记或解除根。
- 无共享的树可以用 `Box`，有统一销毁时间的临时图也适合 arena 或索引。`Gc<T>` 要求 `T: 'static`，程序文本、解析缓冲、临时帧都可独立使用自己的生命周期。
- 用 `GcCell` 表达可变 GC 边。一个 `borrow_mut()` 可以覆盖多次连续修改。对长向量单点修改，可以使用 `set_edge`、`push_ref`、`push`、`pop`、`replace_at` 和 `swap_indices`。取出旧句柄用 `replace_at`，只需覆写用 `set_edge`。固定度图可用 `GcCell<[Option<Gc<Node>>; N]>`。普通数值字段可直接用支持 `Trace` 的 `Cell<u32>` 等。
- 守卫的冲突规则与 `RefCell` 相似。`try_borrow_mut` 可用于处理冲突。借用状态下回收是受支持的，泄漏写守卫会永久锁住该单元并可能延长对象存活时间。

[解释器与图实验](docs/evolution.zh-CN.md)展示了这两种写法的成本。解释器里，只有 1/16 的调用需要保留闭包。其余调用改用普通借用后，本机的总耗时从 64.39 ms 降至 24.49 ms。每个节点固定四条出边时，内联可空数组配合 `set_edge` 也能省掉每个邻接表单独的缓冲区。这些数据包含应用本身减少的工作。

## 运行时

分配会自动推进回收。默认每个线程独立管理一座非移动堆，所有工作都在该线程完成。老代标记和大批析构可以分片执行。不同线程无需一起暂停。原有的 `Gc<T>`、`GcCell<T>` 和派生宏用法保持不变，`Gc<T>` 仍不能跨线程传递。

| 入口或功能 | 行为 |
| --- | --- |
| `force_collect()` | 取消未完成的快照，排空待析构队列，再同步追踪当前堆并回收 |
| `collect_young()` | 追踪整个年轻代并晋升幸存者。不可达的老对象可能继续保留 |
| `collect_step(n)` | 推进本轮老代标记或析构，返回本轮是否完成。`n` 为正的对象预算，按页处理时最多额外访问 63 个对象 |
| `collect_step_for(duration)` | 用正的时间目标推进本轮回收。到期检查在批次之间进行 |
| `unstable-config` | 暴露 `configure`、`set_incremental`、`set_slice_target` 与 `set_nursery_policy` |
| `unstable-stats` | `stats()` 和 `metrics()` 提供当前线程的计数和容量。页字节数不包括容器的外置缓冲或并发快照 |
| `profile` | 启用统计和分阶段时钟。测应用耗时时建议关闭 |
| `concurrent` | 编入实验性后台标记。还需在使用它的线程调用 `set_concurrent_marking(true)` |
| `serde` | 对 `Gc` 与 `GcCell` 的值进行序列化。普通树形序列化不能保留环或共享身份 |
| `nightly` | 上游兼容的实验性非定长类型支持，需 nightly Rust |

通常无需手动调用任何回收入口。若解释器有空闲时间，可以在每次事件循环中按需调用一次 `gc::collect_step_for(std::time::Duration::from_micros(50))`。返回 `false` 时可留待下一次空闲时间继续。每次在空闲状态调用都会启动一轮新的大回收。初始根快照、年轻代、回收收尾、用户回调、复活复查和异常恢复都可能超出目标，不能用它承诺硬实时上限。

默认的年轻代新分配预算为 128 KiB，目标占用比例为 0.7。小批幸存者有机会再经历一次小回收。持续高存活且有跨代写入时，满足条件的年轻代可短期整体晋升，可能保留更多垃圾。应用需要逐次追踪时，可在 `unstable-config` 下调用 `gc::set_nursery_policy(gc::NurseryPolicy::Eager)`。自动增量切片默认处理 512 个对象，可用 `gc::set_slice_target(Some(duration))` 再加时间目标。

`stats().collections_performed` 统计完成的小回收和大回收。独立切片和保守晋升窗口不计入。逻辑死亡槽已从 `bytes_allocated` 和 `live_objects` 扣除，直至执行 Rust 析构前仍占用物理页，可通过 `pending_drops`、`pending_drop_bytes` 与 `reserved_bytes` 区分。旧应用的调参和指标阈值需要重新评估。

### 可选后台标记

给上面的依赖加上 `"concurrent"` 特性后，可在持有长期稳定对象图的线程启用后台标记。建议仅在有额外 CPU 资源且实际负载测出收益时启用。单 CPU 上，同一并发构建开启后台标记后，稳定语法树的应用批次 P99 从 399 µs 升至 581 µs。

```rust
if std::thread::available_parallelism().is_ok_and(|n| n.get() > 1) {
    gc::set_concurrent_marking(true);
}
// 照常创建和使用 Gc。以上检查只是一个提示，不能确定其他 CPU 是否空闲。
// 退出该模式时可调用 gc::set_concurrent_marking(false)，它会等待工作线程退出。
```

后台线程只遍历不可变的整数邻接表。所有用户 `Trace`、`Finalize`、Rust `Drop`、年轻代处理与清扫都留在原线程。程序仍能跨回收保留合法的普通借用。快照需要额外内存，改写密集的大图会主动切回本地标记。编译该特性即有额外元数据和屏障成本。具体数据见[本轮实测](docs/evolution.zh-CN.md)。

## 限制与验证

这是含 `unsafe` 内核的研究级实现，尚未经过独立安全审计。根快照、单个巨大容器、终结器、单次析构和页表更新仍可能造成长停顿。
使用 `#[derive(Trace, Finalize)]`。自行实现 `unsafe trait Trace` 或忽略字段前请读[安全契约](docs/design.md)。
`Finalize` 可以访问图，可能因复活而执行多次。避免在其中触发 GC 或分配新的 `Gc`。需要确定销毁时间的资源由普通 Rust 所有权管理。
线程退出时仍有其他 TLS 根、线程正在 panic 或终结器失败时，可能保留部分页面。

```sh
cargo test --locked --workspace --features "derive serde profile unstable-config"
cargo test --locked --workspace --features "derive serde profile unstable-config concurrent"
cargo test --locked --examples --features "derive profile"
cargo run --locked --example interpreter --features derive
cargo run --locked --manifest-path validation/renamed/Cargo.toml
```

如果使用附带 `vendor/` 的离线包，请进入解压后的 `ygc/` 目录，在该目录运行 `cargo test --offline --locked --workspace --features "derive serde profile unstable-config"`。它包含 Cargo 依赖和对应许可，编译器及其他语言的运行时需由本机提供。作为其他程序的路径依赖时，Cargo 从调用项目目录向上查找配置，独立应用需要自己的依赖缓存或 vendor 配置。

查看 [CHANGELOG](CHANGELOG.md) 和 [LICENSE](LICENSE)。
