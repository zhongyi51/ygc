# ygc

给 Rust 循环对象图用的单线程、非移动、分代垃圾收集器。沿用
[rust-gc 0.5.1](https://github.com/Manishearth/rust-gc/tree/292287d0adc537832713dad68d2eb71ef4d2bdd2)
的 `Gc<T>`、`GcCell<T>`、`Trace` 与 `Finalize`，保留 MPL-2.0 许可和上游提交历史。
当前为本地开发版 `0.1.0`，未发布到 crates.io。运行时默认无第三方依赖，最低 Rust 1.89。

[设计与安全边界](docs/design.md) · [性能报告](docs/performance.zh-CN.md) · [交互图表](docs/profiling.html) · [复现基准](benchmarks/README.md) · [验证记录](docs/validation.md) · [解释器示例](examples/interpreter.rs)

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

## 运行时

分配触发自动回收。每种类型使用带位图的页，存活的新对象直接晋升。修改过的老对象通过写屏障记录，大堆的老代标记按对象数分片。地址稳定，`Gc<T>` 不能跨线程传递。没有全局停顿或后台 GC 线程，当前线程仍会在回收时暂停。

| 可选入口 | 适用情形 |
| --- | --- |
| `force_collect()` | 立即完整追踪当前线程的堆，取消未结束的增量快照 |
| `collect_young()` | 收年轻代，允许不可达的老对象等到下一次大回收 |
| `collect_step(n)` | 在解释器调度点主动推进老代标记，返回本轮是否已完成。`n` 是正的对象预算 |
| `unstable-config` | `configure`、`set_incremental`。默认年轻代分配预算 128 KiB，`used_space_ratio` 为 0.7 |
| `unstable-stats` | `stats()` 与 `metrics()` 给出线程级计数，页字节数不包括外置容器缓冲 |
| `profile` | 启用统计和分阶段时钟，适合诊断，测吞吐时关闭 |
| `serde` | 对 `Gc` 与 `GcCell` 的值进行序列化。普通树形序列化不能保留环或共享身份 |
| `nightly` | 上游兼容的实验性非定长类型支持，需 nightly Rust |

`GcConfig::threshold` 现在表示自上次年轻代清理以来的分配量。旧版基于当前总占用动态调整阈值。`stats().collections_performed` 计入已完成的小回收和大回收，单独的标记切片不计入。旧应用的调参和指标阈值需要重新评估。

## 限制与验证

这是含 `unsafe` 内核的研究级实现，尚未经过独立安全审计。分片能平摊老代标记，根快照、单个巨大容器、终结器和清扫仍可能造成长停顿。
使用 `#[derive(Trace, Finalize)]`。自行实现 `unsafe trait Trace` 或忽略字段前请读[安全契约](docs/design.md)。
`Finalize` 可以访问图，可能因复活而执行多次。避免在其中触发 GC 或分配新的 `Gc`。需要确定销毁时间的资源由普通 Rust 所有权管理。
线程退出时仍有其他 TLS 根、线程正在 panic 或终结器失败时，可能保留部分页面。

```sh
cargo test --locked --workspace --features "derive serde profile unstable-config"
cargo test --locked --examples --features "derive profile"
cargo run --locked --example interpreter --features derive
cargo run --locked --manifest-path validation/renamed/Cargo.toml
```

如果使用附带 `vendor/` 的离线包，请进入解压后的 `ygc/` 目录，在该目录运行 `cargo test --offline --locked --workspace --features "derive serde profile unstable-config"`。它包含 Cargo 依赖和对应许可，编译器及其他语言的运行时需由本机提供。作为其他程序的路径依赖时，Cargo 从调用项目目录向上查找配置，独立应用需要自己的依赖缓存或 vendor 配置。

查看 [CHANGELOG](CHANGELOG.md) 和 [LICENSE](LICENSE)。
