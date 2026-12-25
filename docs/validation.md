# 验证两套堆

从仓库根目录执行。稳定版使用 Rust 1.89、Clippy 和 rustfmt，脚本依赖 Python 3 和 Linux 工具。CI 脚本见 [rust.yml](../.github/workflows/rust.yml)。

## 构建与正确性

```sh
validation/check.sh
YGC_ORACLE_SEEDS=128 cargo test --locked --release --features profile,serde --test local
python3 shared/tools/stress.py --rounds 10
```

`--all-features` 会选中共享堆。检查脚本还独立构建本地堆、无派生宏、`serde`、`profile` 和 Tokio 组合，运行示例、文档测试、Clippy、独立的共享包和[改名依赖的消费者](../validation/consumer.py)。消费者编译 README 中的 Rust 程序，也验证无效输入是否被拒绝。

- [通用测试](../tests/portable.rs)在两个后端使用相同的根、借用、投影、改边、裸指针与析构操作。[随机图](../tests/graph.rs)将回收后的存活集合与独立可达性模型对照。
- [本地测试](../tests/local.rs)覆盖线程专属资源、对齐、零大小对象、配置中断和 `LocalSet`。[写屏障模型](../tests/local/barrier_model.rs)枚举 1,536 个改边组合。[增量模型](../tests/local/oracle.rs)检查每步都保留所有从根可达的对象，并在完成清扫后检查保留图的闭包。由于允许保守存活，只在完整同步回收后要求与可达集合相等。
- [共享堆验证](../shared/docs/validation.zh-CN.md)包括跨线程移交、并发快照、写入失效和资源析构。[等待队列测试](../shared/tests/pressure.rs)在快照之后阻塞析构，检查全量请求、分批通知、取消和新触发的自动回收。[压力脚本](../shared/tools/stress.py)用独立进程隔离全局配置，对每个进程设置超时。

## 动态检查

安装 `nightly-2025-09-15`、`miri` 和 `rust-src` 后执行。地址和线程检测分别需要支持相应 sanitizer 的 x86-64 Linux 环境。

```sh
export RUSTUP_TOOLCHAIN=nightly-2025-09-15
validation/miri.sh
shared/tools/sanitizers.sh address
shared/tools/sanitizers.sh thread
```

Miri 用默认借用模型与 Tree Borrows 执行两套堆的测试。指针操作按严格来源与符号对齐检查。共享堆的阻塞信箱涉及 `parking_lot_core` 的整数转指针，单独按 Miri 默认来源规则运行。部分长时间和真实调度测试在 Miri 下缩小或跳过。动态检查只覆盖受测路径，不能穷举线程交错或保证暂停上界。

## 工作负载与历史数据

[当前基准](../benchmarks/README.md)按 56 种配置检查解释器、常规与高改写图、Tokio 和分堆运行，同时保留 gc 0.5.1 对照。总耗时包含最后排空。同步批次 p99 和异步轮次 p99 衡量业务时间，不能直接解释成 GC 暂停。正式对照需要独立的进程、重复轮次和稳定的 CPU 配额。

[原始双后端对照](features.zh-CN.md)、[共享堆与 Tokio 实验](ownership.zh-CN.md)和[旧版本验证记录](https://github.com/zhongyi51/ygc/blob/0f20bf1603bd947b7c0cbecd7330c916a6d35a2f/docs/validation.md)注明了各自的受测版本。可以直接在当前目录核对已保存的统计表。

```sh
python3 validation/direct.py --verify-tables --out docs/feature-results
python3 validation/compare.py verify-tables --out docs/feature-results
python3 validation/ownership/check.py
```

## 为什么移除本地辅助标记

使用清理前的 [0f20bf1](https://github.com/zhongyi51/ygc/tree/0f20bf1603bd947b7c0cbecd7330c916a6d35a2f) 测试三个构建状态。基准为未编入 `local-mark` 的本地堆，实验组编入并调用 `set_concurrent_marking(true)`，另用相同二进制关闭辅助线程作为对照。下表给出实验组相对基准的变化，括号为 95% 配对重采样区间。吞吐越高越好，p99 和峰值 RSS 越低越好。

| 同步负载 | 每进程提交任务 | 吞吐变化 | 256 步批次 p99 变化 | 峰值 RSS 变化 |
| --- | ---: | ---: | ---: | ---: |
| 解释器 | 0 | −5.8% (−14.1, +6.7) | +15.5% (−59.4, +66.9) | +4.3% |
| 复杂图 | 0 | −6.4% (−29.0, +13.8) | +0.7% (−12.1, +20.2) | +2.5% |
| 高频改边图 | 0 | +0.5% (−9.3, +14.1) | +2.0% (−12.6, +9.8) | +1.4% |
| 稳定语法树 | 26–27 | +1.1% (−10.9, +18.8) | −12.9% (−21.9, +5.5) | +31.1% |

语法树相对同一二进制关闭辅助线程的对照，吞吐变化为 −2.3%，p99 变化为 +0.4%，峰值 RSS 增加 27.7%。在这些输入上，额外的快照和失效逻辑没有带来稳定的端到端收益。旧版在少数只看前台回收时间的指标上有收益，见[历史报告](evolution.zh-CN.md#后台标记的适用范围)。这些结论只适用于原来的线程本地辅助标记，跨线程共享对象仍用 `concurrent`。

Rust 1.89 release，Linux x86-64，固定在两个逻辑 CPU，21 轮随机配对，每次启动独立进程。解释器和语法树各 1,048,576 步，两种图各 524,288 步。预热 3 次，每次为正式规模的八分之一。任务计数包括预热。吞吐按包含排空的总耗时计算，p99 取最近秩。逐轮求相对变化，再取中位数，按轮有放回重采样 5,000 次。共享云主机有明显调度波动，跨零的区间不能证明等效。
