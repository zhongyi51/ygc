# 基准与原始数据

当前的 Rust 基准都在 [shared/lab](../shared/lab/README.md)。它通过同一个 `ygc` 公开入口测试线程本地堆和共享堆，同时保留上游 `gc 0.5.1` 对照。解释器、图操作、校验和与采样边界共用一份实现。

## 在当前版本运行

从仓库根目录运行。需要 Linux、Rust 1.89+、C 编译器、Python 3.10+ 和 `taskset`。快速测试会核对计算结果与样本数，正式计时请去掉 `--quick`，增加重复轮数并使用独立的输出目录。

```sh
python3 validation/compare.py build
python3 validation/compare.py run --quick --reps 1 --out target/smoke
python3 validation/compare.py verify --out target/smoke
```

跨语言实验继续使用本目录的 [Java](Bench.java)、[Go](bench.go)、[JavaScript](bench.js) 和 [RSS 采样器](tools/rss.c)。安装 JDK、Go、Node.js 后执行 `shared/tools/build-cross.sh`，再按[实验手册](../shared/lab/README.md)选择负载。测量中的批次、任务轮次和 GC 暂停各有不同边界。

## 保留的历史实验

- [首版和上游 gc 的对照](../docs/performance.zh-CN.md)及[交互报告](../docs/profiling.html)使用首版运行时。
- [分批析构、晋升与辅助标记](../docs/evolution.zh-CN.md)及[交互报告](../docs/evolution.html)记录 0.1 的策略比较。
- [结果目录](results/)保留两轮实验的过程数据。`node benchmarks/tools/check-report.js` 和 `node benchmarks/tools/check-evolution.js` 可以离线核对图表。

这些实验的脚本会改写当时的运行时代码，依赖已移除的接口。要检查脚本或重建历史二进制，可在完整克隆中把[清理前的源码](https://github.com/zhongyi51/ygc/tree/0f20bf1603bd947b7c0cbecd7330c916a6d35a2f/benchmarks)检出到单独目录，再按当时的 `benchmarks/README.md` 选择对应的受测提交。

```sh
git worktree add --detach ../ygc-legacy 0f20bf1603bd947b7c0cbecd7330c916a6d35a2f
```
