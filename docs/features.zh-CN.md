# ygc 0.2 的两种堆

在应用里开启 `concurrent` 会同时改变分配器、句柄、可变边和回收调度。只在同一线程使用的解释器、彼此隔离的图、Tokio 当前线程上的 `LocalSet` 可以保留默认模式。需要把 `Gc` 送进另一线程或可迁移任务时选择共享堆。[接入示例](../README.md) · [共享堆算法](../shared/docs/design.zh-CN.md) · [此前的跨语言测试](../shared/docs/performance.zh-CN.md)

## 实现边界

| 项目 | 默认线程本地堆 | 共享堆 |
|---|---|---|
| 对象 | `Trace + 'static`，可含本地资源 | `Trace` 同时要求 `Send + Sync + 'static` |
| 根与边 | 带根标记的句柄、页位图、借用写屏障 | 原子句柄计数与变更版本，扫描时扣除内部拥有边 |
| 读 `&T` | 不增加根计数 | 不增加原子计数 |
| `GcCell` | 动态借用计数，维护脏源和增量屏障 | 同步读写锁，写入使当前扫描失效。收集器遇忙会保守保留 |
| 回收 | 分代收集，按页增量标记与分批析构 | 默认后台遍历和回收，可改成分片、重叠或调用线程同步执行 |
| 64 位句柄布局 | `Gc<u64>` 8 B，`Option<Gc<u64>>` 16 B | 两者均为 8 B |

两种实现都保持地址稳定。默认版用 `Cell` 存放需要就地修改的根标记，外层 `Option` 不能复用内部的空指针表示。双方的 `GcCell` 和对象头也有不同布局，单看句柄无法推算整图内存。

`Trace` 由库对隐藏的布局接口统一实现。派生宏根据依赖包实际启用的特性导出，调用者无需复制 `cfg` 条件。普通字段由同一份模式匹配展开。跟踪边的类型禁止自定义 `Drop`，独立资源可用 `Leaf<T>` 或 `#[trace(leaf)]`。本地版直接支持已知不含跟踪边的 `Rc` 和 `RefCell` 组合。共享版对不透明数据也执行线程约束。

0.1 兼容包单独构建。兼容构建会编译终结回调、复活检查及旧的手写跟踪接口。主包不编译这些回调，也无需为它们设置页标志、记录新增根或执行全堆候选遍历。普通 Rust 析构器仍由回收器执行。辅助标记特性 `local-mark` 只能在本地堆使用，且默认未开启辅助线程。

## 如何复现

在 Linux x86-64 上准备 Rust 1.89+、Python 3.10+、C 编译器与 `taskset`。在仓库根目录运行，保留 Python 断言并避免与其他 CPU 密集任务同时计时。

```sh
python3 validation/compare.py build
python3 validation/compare.py run --quick --reps 1 --out target/smoke
python3 validation/compare.py run --reps 11 --out target/study
python3 validation/compare.py verify --out target/study
```

[驱动程序](../validation/compare.py) 复用 [Rust 负载](../shared/lab/src/work.rs)、[独立整数模型](../shared/tools/oracle.py) 与[样本校验](../shared/tools/measure.py)。`build` 生成四个 release 可执行文件，分别引用 gc 0.5.1、0.1 兼容包、主包默认堆与主包共享堆。共享的实验程序还启用了异步辅助接口。同步实验不启动 Tokio 运行时。每轮对 60 个配置打乱顺序，每次启动全新进程。

- `sync` 和 `one` 都只有一个业务线程，前者允许后台回收使用额外 CPU，后者将整个进程固定到同一颗逻辑 CPU。`inline` 仍使用共享堆的原子和锁，但把自动回收放回调用线程。`bg` 是默认的后台调度。
- `tokio` 同时测 16 个任务在当前线程和多线程运行时上的表现。`isolation` 对比 3 个独立线程本地堆和 3 个工作线程的共享堆，均用 24 个任务。只有可划分所有权、无需互相传递对象的程序才能使用分堆方案。
- `vm` 为每次调用分配逃逸环境。`vm-borrow` 只保留每 16 次中的一次，其余使用 Rust 借用。`graph` 和 `graph-hot` 分别每 8 次和每次重写边。完整运行还核对收集结束后的对象总数。
- `total_ms` 包含负载和末次强制排空。`cpu_ms` 累加所有线程的进程 CPU 时间。`batch_p99_us` 是每次运行中处理一批业务的第 99 百分位。`round_p99_us` 还计入让出和恢复执行的时间。两者均不等于 GC 暂停时间。分位数使用向上取整的最近秩，再取各进程分位数的中位数。
- [单操作基准](../benches/operations.rs) 在无争用、无计时区间内分配和收集的条件下测量。每个进程预热后做 7 组，每组 262,144 次，记录中位数。绝对值包含循环和优化屏障开销。也可以运行 `cargo bench --bench operations` 和 `cargo bench --bench operations --features concurrent`。

## 正确性检查

`validation/check.sh` 分开验证本地和共享构建。只跑 `--all-features` 会错过默认堆。独立 Rust 2024 消费者在同一个依赖图中直接依赖两个包，检查宏别名、未开启增强能力时的依赖树和错误类型。未启用派生宏也可以使用内建类型。

[随机图对照](../tests/graph.rs) 分别运行 512 组，独立计算强根闭包并检查析构次数。[本地测试](../tests/local.rs) 在持有可变 `RefCell` 借用时回收，同时检查本地资源和自定义哈希构造器。[共享测试](../tests/concurrent.rs) 验证创建者线程退出、跨线程改图和 Tokio 任务传递。另有[通用接口](../tests/portable.rs)、[共享堆并发交错](../shared/docs/validation.zh-CN.md)与[旧版验证](validation.md)。

这些验证覆盖特定输入与调度。并发交错无法穷举，增量预算也无法限制任意用户析构器的耗时。
