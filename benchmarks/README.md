# 复现实验

本目录是独立的 Cargo 工作区。`old` 从 crates.io 锁定 `gc 0.5.1` 和 `gc_derive 0.5.0`。`new` 从上级目录构建。主 Rust 对照只切换引用的包，循环主体相同。其他运行时使用对应的手工移植。参见[性能报告](../docs/performance.zh-CN.md)与[机器和编译器记录](results/environment.txt)。

## 快速开始

Linux 需要 `taskset`、C 编译器、Rust 1.89+、Python 3.10+，无需安装 Python 包。下列命令从 `benchmarks/` 运行，测试结果写入 `tmp/`。

```sh
python3 tools/build.py --rust-only
python3 tools/run.py --quick --engines old new --cases vm graph --reps 2 --out tmp/auto.jsonl.gz
python3 tools/analyze.py --folder tmp --suites auto --subset
```

完整复测另需 Go、支持分代 ZGC 的 OpenJDK 21、Node.js 和带 `callgrind_annotate` 的 Valgrind。
使用可用 CPU 编号，可先执行 `taskset -pc $$`。不传参数时脚本取最小的可用 CPU 并写到 `tmp/reproduction/`。

```sh
tools/reproduce.sh 2 tmp/reproduction
```

如只需从随附原始数据重建 CSV、校验和与报告，运行以下命令。不要用 `python -O`，它会关闭断言。

```sh
python3 tools/analyze.py
python3 tools/degree.py --analyze-only
python3 tools/analyze.py --folder results/replication --suites auto
python3 tools/report.py
node tools/check-report.js
```

`tools/run.py` 独立运行时默认写 `results/<suite>.jsonl.gz`。希望保留已有数据时用 `--out`。`--quick` 的工作量和热身长度与正式实验不同。`--subset` 允许只校验选定的组合。

## 实验组

| 文件前缀 | 进程数 | 变量 |
| --- | ---: | --- |
| `auto` | 46 × 15 | 默认策略。每次运行单独进程、三轮短热身、显式清空后计时 |
| `replication/auto` | 46 × 15 | 同一批可执行文件，换随机顺序种子 731927，再完整运行一遍。主实验种子为 20261217 |
| `probes` | 30 × 9 | 额外的暂停探针与阶段计时，仅用于剖析 |
| `controlled` | 12 × 9 | 关闭按分配触发的回收，65,536 次操作，建图后先全收，再每 512 次强收一次 |
| `threshold` | 48 × 9 | 32、64、128、256、512、1,024 KiB 初始预算。旧版会根据存活量调高预算 |
| `borrowed` | 18 × 11 | 只对 Rust 图操作切换定长布局及按引用写边 |
| `degree` | 64 × 11 | 1 至 16,384 条边，单点更新与合并借用。计时区内无分配和回收 |
| `callgrind` | 16 | 独立的小规模模拟，包含进程启动与末次全收，不参与耗时比较 |

`run.py` 固定随机种子，以整轮为单位打乱顺序，记录引擎、负载、轮号和每批耗时。主实验默认 `GcConfig`，`sync` 只关闭自动增量标记。`fast` 使用 `replace_at` 或 `swap_indices`。`by-ref` 通过 `set_edge` 接收借用。`old-array` 和 `new-array` 把 `Vec<Gc<Node>>` 换成 `Option<[Gc<Node>; 4]>`。`optional` 和 `optional-ref` 均使用 `[Option<Gc<Node>>; 4]`，只有后者按引用写入。

`tools/degree.py` 和 `tools/degree.rs` 隔离一次索引更新成本，目标为 256 个有外部根的共享节点。次数为 `max(4096, min(524288, 2^24 / degree))`。先建表并全收，不做三次热身，计时后丢弃外部目标集合再全收并计算校验值。`degree.csv` 为每次更新的中位纳秒数。`single` 每次借用一次，`batch32` 每 32 次借用一次，`once` 整批只借用一次，`replace` 返回旧值，`borrowed` 直接写新边。不同节点度数的总操作数可能不同。

## 负载和公平性

- `vm` 执行 1,048,576 次。10 条字节码，栈式无符号 32 位算术，每次创建两个互引环境。每 16 次保留闭包到 256 槽缓存，每 32 次尝试调用已有闭包。`vm-borrow` 用局部数值引用执行不逃逸的 15/16 次调用，只对需要保留的闭包分配两帧。它是 Rust 应用层实验，不能算作相同分配量下的 GC 加速。
- `graph` 初始化 16,384 个常驻节点，每个节点四条真实引用，包含环、跨步边和异或连接。每次新建两个互引节点，走六跳并校验第七个节点。共 262,144 次，每 8 次写一条常驻到临时的边，每 64 次改一条常驻间的边。`graph-hot` 每次保留临时节点，`graph-cold` 只在第 0 次保留临时节点。Rust 通过嵌套共享守卫和 `&Node` 遍历。
- `leaf` 连续创建并立刻放弃 1,048,576 个 `Gc<u64>`。`retain` 保留 262,144 个根至求和结束。`swap` 对含 4,096 个句柄的向量交换 4,096 次。
- Python 参考模型对 VM 直接计算算术表达式，对图只使用整数编号邻接表。每次运行的结果都必须等于独立模型的值。校验和相同可以发现部分语义偏差，不能保证分配优化、逃逸分析、JIT 和对象布局完全相同。
- 实际比较的是整个负载，包括建图、分配、访问、循环、结果计算和 Rust 栈上句柄的释放。进程启动和热身单列在计时区外，计时中仍可能发生 JIT。`ns` 不包括最后主动清理，`drain_ns` 是单独调用 `force_collect`、`runtime.GC`、`System.gc` 或 `global.gc` 的耗时。Rust 每次清理后断言占用槽字节为零。其他运行时的主动清理完成语义不同。
- 所有线程均继承同一逻辑 CPU 的亲和性。Go 用 `GOMAXPROCS=1 GOGC=100`。Java 启用 `-Xbatch -XX:ActiveProcessorCount=1 -Xms32m -Xmx128m`，分别选 `-XX:+UseG1GC` 和 `-XX:+UseZGC -XX:+ZGenerational`。Node 用 `--expose-gc --max-old-space-size=128`。Rust release 使用 thin LTO 与一个代码生成单元。这些上限和各运行时内存统计不可直接等同。
- `tools/rss.c` 使用小型独立父进程与 `wait4` 测峰值 RSS，避免把 Python 驱动的历史峰值算进去。该数包含启动、热身、执行、最后回收及运行时本身。`heap_bytes` 在不同运行时定义不同，Rust 仅记已占用的槽字节。

## 分位数和剖析

`*.jsonl.gz` 保留每次运行及每批原始纳秒数。`*.csv` 的 `median_ms`、`min_ms`、`max_ms` 是各进程工作负载耗时的中位和范围。`including_drain_ms` 先在每次运行里相加再取中位。`batch_p99_us` 对各次运行分别使用最近秩法取 P99，再取进程间中位。一般每批 512 次，`swap` 为 8 次。建图和末尾计算在总耗时内、批次样本外。`speedups.csv` 按同一轮配对，做 10,000 次有放回重抽样，以两组中位数之比的 2.5% 和 97.5% 分位作为描述性区间。`median_pair_ratio` 另给出同一轮中旧耗时除以新耗时的比值中位数。该区间不估算换机器、换参数或换程序的影响。

`probes` 中 Rust 的计时仅在临时源副本插入。旧版围绕 `collect_garbage`，新版围绕 `auto_collect`，包括单独标记切片。新版另打开 `profile`，记录标记、终结含复标、清扫含析构等时间。`cycles` 只计完整结束的回收，所以可能比自动入口次数少。`pause_p99_us` 合并同一引擎与负载的所有事件再取分位，`median_longest_us` 是各进程最慢一次的中位。少量事件的 P99 几乎等于最大值，探针也有开销。

Go 通过 `runtime.MemStats.PauseNs` 按周期取暂停总和，并校验 256 个样本的环形缓冲没有截断。G1 用 `-Xlog:gc`，分代 ZGC 用 `-Xlog:gc+phases=info` 的 Pause 行，可能一个周期有多个事件，且不含全部分配阻塞。V8 用 `--trace-gc-nvp`，精度约 0.1 ms，`cycles=-1` 表示未通过统一接口取得周期数。Java 和 V8 仅解析 BEGIN 和 END 之间的日志。请用批次延迟比较应用体验。

Callgrind 使用相同的无预热短负载，VM 65,536 次、图 32,768 次，`I1=32768,8,64`、`D1=49152,12,64`、`LL=33554432,16,64`。`events.csv` 的 `Ir` 为模拟执行指令，`D1mr`、`D1mw` 为模拟一级数据缓存读写未命中。按函数归因的文本随附在 `results/callgrind/`，内联函数可能按调用位置显示。模拟事件不能换算成真实硬件周期。
