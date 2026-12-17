# 复现实验

本目录是独立的 Cargo 工作区。`old` 从 crates.io 锁定 `gc 0.5.1` 和 `gc_derive 0.5.0`。`new` 从 [0.1 兼容包](../local/README.md) 构建。对照根包的两种模式，请看[新的 feature 实验](../docs/features.zh-CN.md)。主 Rust 对照只切换引用的包，循环主体相同。其他运行时使用对应的手工移植。参见[性能报告](../docs/performance.zh-CN.md)与[机器和编译器记录](results/environment.txt)。

## 本轮增量和后台标记对照

[结果与解读](../docs/evolution.zh-CN.md) · [本轮离线图表](../docs/evolution.html) · [原始进程数据](results/evolution/) · [机器与编译器](results/evolution/environment.txt)

本轮计时代码来自 `ce91f2b`，可用页表的独立对照使用 `cb5adf1`。上一版 ygc 为 `0ffc8f7`，与上游的 `gc 0.5.1` 分组比较。下面命令从 `benchmarks/` 执行。需要 Linux、Python 3.10+、Rust 1.89+、C 编译器和 taskset。Python 断言负责验证数据，禁止使用 `-O`。

### 比较两个版本

```sh
python3 tools/test_evolution.py
python3 tools/evolution.py build --worker
python3 tools/evolution.py run --quick --cases vm graph-hot ast --reps 2 --probes 2 --compare before after --out tmp/quick-evolution
```

默认从 Git 读取 `0ffc8f7`。无 Git 历史时，加上 `--baseline /path/to/previous-ygc` 指定旧代码。在配套离线包内可直接用 `python3 tools/evolution.py build --worker --baseline ../../ygc-0ffc8f7`。只测当前版可使用 `build --current-only --worker`，再为 `run` 指定 `--engines after compiled concurrent`。若只改了后台特性代码，可单独 `build --worker-only`。`--quick` 主要用于检查编译与计时流程，短负载可能在图稳定前就结束。

- `before` 和 `after` 的应用源相同，运行时版本不同。临时副本中的计时开关与环境读取在热身前完成。应用数据来自未插桩构建。探针构建在临时副本记录每个自动回收入口和阶段时间，不修改源库。各构建的输入摘要、二进制 SHA-256、工具链和特性见每组的 `manifest.json`。临时路径和调试信息可能导致本地二进制哈希不同。
- `compiled` 和 `concurrent` 使用同一可执行文件，仅后者调用 `set_concurrent_marking(true)`。`after` 没有编入该特性。双核实验允许使用逻辑 CPU 2、3，单核实验固定到 CPU 2。运行时仍可根据改写比例或后台任务状态选择本地标记。
- `eager`、`two`、`after` 分别为立即晋升、固定二次存活测试、自适应晋升。`us25` 和 `us75` 对自动切片加软时间目标。`sync` 关闭自动增量大回收。
- `graph-shift` 每 32,768 次操作切换一次新环保留策略。`old-edges` 在 64 个老宿主的各 2,048 个槽上更新指向常驻目标的单边，同时分配短命对象。`cache` 只保留最近 512 个整数句柄。`ast` 用普通借用查找一棵 65,535 节点的稳定树，求值时创建循环帧。其余负载沿用下文首版定义。各负载都核对独立整数参考实现。

### 全部测量

完整命令另需 Go、OpenJDK 21、Node.js、Valgrind 和 `callgrind_annotate`。双时钟补测仅支持 Linux x86-64。先用 `taskset -pc $$` 确认可用逻辑 CPU，再按需改编号。选择新输出目录可保留随附结果。

```sh
python3 tools/evolution.py build --worker --pool-control
python3 tools/evolution.py build --thread-clock --pool-control
python3 tools/build.py --probes
sh tools/measure-evolution.sh 2 2,3 tmp/next
sh tools/measure-pool.sh 2 tmp/next
python3 tools/batch_positions.py --base tmp/next
python3 tools/callgrind.py --revisions --cases vm vm-borrow graph-hot graph graph-shift graph-cold ast old-edges cache --out tmp/next/callgrind
python3 tools/evolution_report.py --base tmp/next --out tmp/next/report.html
```

无 Git 历史时，把两条 `evolution.py build` 命令中的 `--pool-control` 都替换成 `--baseline ../../ygc-0ffc8f7 --pool-control ../../ygc-cb5adf1`。离线包随附这两个最小源码树，编译使用当前应用和当前探针。

| 目录 | 独立进程数 | 内容 |
| --- | ---: | --- |
| `main` 和 `replication` | 各 528 | 11 个负载 × 2 个版本 ×（15 轮应用 + 9 轮探针），使用相同二进制和不同顺序种子 |
| `policy` | 756 | 7 个负载 × 6 种策略 ×（11 轮应用 + 7 轮探针） |
| `worker` | 360 | 5 个负载 × 3 种构建与开关组合 ×（15 轮应用 + 9 轮探针） |
| `one-cpu` | 72 | 2 个负载 × 2 种开关状态 ×（11 轮应用 + 7 轮探针） |
| `cross` | 774 | 六种运行时配置的 360 轮未插桩对照与 216 轮探针，另有 198 轮 Rust 读写接口与布局对照 |
| `thread` | 252 | 6 个负载 × 2 个版本 × 21 轮双时钟探针，额外检查反复出现的慢点 |
| `pool/app` 与 `pool/clock` | 168 | 高频图和冷热切换图 × 2 种可用页表 ×（21 轮应用 + 21 轮双时钟） |
| `callgrind` | 18 | 独立的指令与缓存模拟，不计入上述 3,438 个计时进程 |

### 只重算结果

只需 Python 即可运行 `python3 tools/verify_evolution.py`。它在临时目录重算各表和报告，逐字节对照，另核对 Callgrind 文本与模拟计数。用 `node tools/check-evolution.js` 可离线检查全部对照和负载切换。

下列命令可分别从原始 gzip JSONL 重算 CSV 并核对校验和。可先复制一份 `results/evolution`，将 `out` 改为副本路径，避免覆盖原始汇总。

```sh
out=results/evolution
python3 tools/evolution.py analyze --out "$out/main"
python3 tools/evolution.py analyze --out "$out/replication"
python3 tools/evolution.py analyze --combine "$out/main" "$out/replication" --out "$out" --compare before after
python3 tools/batch_positions.py --base "$out"
python3 tools/evolution.py analyze --out "$out/policy" --compare eager after --compare after us25 --compare after us75
python3 tools/evolution.py analyze --out "$out/worker" --compare compiled concurrent --compare after concurrent
python3 tools/evolution.py analyze --out "$out/one-cpu" --compare compiled concurrent
python3 tools/evolution.py analyze --out "$out/thread"
python3 tools/evolution.py analyze --out "$out/pool/app"
python3 tools/evolution.py analyze --out "$out/pool/clock"
python3 tools/evolution.py analyze --combine "$out/pool/app" "$out/pool/clock" --out "$out/pool" --compare vector after --align-pools
python3 tools/analyze.py --folder "$out/cross" --suites auto probes borrowed --subset
python3 tools/evolution_report.py --base "$out"
```

`app.csv` 按进程汇总。主耗时包含初始建图，末次全收另列。`batch_p99_us` 对每进程 512 次操作的批次耗时先求 P99，再取中位数。`peak_rss_mib` 与 `process_cpu_ms` 来自独立 C 启动器的 wait4，覆盖子进程完整寿命，包括热身、输出、线程退出和清理。进程 CPU 时间是所有线程用户态与内核态之和，不能直接和主循环墙钟相减。

`pauses.csv` 的入口 P99 和 P99.9 合并该配置下所有自动触发的探针样本，取从小到大第 ceil(p × N) 项。含初始化，不含热身及末次主动全收。`gc_batch_p99_us` 把同一批内的所有入口时间相加，保留零值批次，逐进程取 P99 后取中位数。`gc_ms` 为每进程所有入口占用的前台时间之和取中位数。老代标记 `old_ms` 包含快照、捕获与轮询，`snapshot_ms` 是其中的根快照子集。`dirty_ms` 覆盖从脏源触达的年轻子图。阶段中位数不保证可加。`gray_pages` 是队列取出次数，一页可多次入队。`gray_slots` 仅统计取出时实际扫描的灰槽。`pending_peak` 在每次入口返回时采样。

`shares.csv` 的 `auto_pct` 是自动回收占整个探针运行耗时的比例，其余列的分母为自动回收耗时。各列先按进程求比，再取中位数。

`batches/positions.csv` 和 `batches/summary.csv` 只使用 `main` 和 `replication` 中调度可重复的两种构建。先按位置对未插桩应用的批次耗时取中位数，选前 ceil(批次数 ÷ 100) 个位置。再在探针中按位置对批内 GC 总时间取中位数，独立排序，排除零值。并列时取靠前的位置。`overlap` 为两份名单的交集大小。`repeat` 是改用两组不同顺序种子各排一次应用耗时后的交集大小。阶段占比在每个探针进程中按应用选中的所有位置合并计算，再取中位数。校验全部进程的回收轮数、末尾占用，以及探针逐次入口的批号和工作计数。未插桩应用没有逐入口记录，匹配只表示相同操作位置在两组运行中都慢，不能认定某次停顿的原因。

`stages.csv` 按入口做的工作分类。`commit` 是大回收收尾或同步大回收，`sweep` 是析构切片，`+minor` 表示同次入口包含小回收。一次切片也可能做保守晋升。`tail_count` 统计达到该组总体入口 P99 的样本，含并列。`contrasts.csv` 中 `reduction_pct` 为 100 × (1 − 第二组 / 第一组)，正值表示减少。按顺序种子分层，配对重抽整轮进程 5,000 次，每次保留进程内所有样本，重新计算组中位数或合并入口 P99 后计算相对变化。区间取 2.5% 和 97.5% 分位。图表用常规变化方向，下降带负号。原始 `events` 列顺序由 `tools/evolution.py` 的 `FIELDS` 定义，批号 0 表示批次之外。

双时钟构建为独立的 `before-thread` 和 `after-thread`，仅支持 Linux x86-64。两次 `CLOCK_THREAD_CPUTIME_ID` 读数均在墙钟计时内。原始 `event_cpu_ns` 与 `events` 逐项配对。`sweep_phases` 只细分本轮增量析构路径，按 `SWEEP_FIELDS` 依次记录批量析构、退还整页、插回可用页表的纳秒数和析构槽数、退页数、可用页表扩容次数。额外计时会增加开销，该组不合入主实验。`clocks.csv` 的两个 P99 独立计算，`cpu_at_max_us` 与最长墙钟样本对应。入口序号从 0 开始。先验证所有进程同一位置的工作计数一致，再列出按位置取墙钟中位数最慢的 10 个位置，见 `recurring.csv`。

`pool/aligned.csv` 只对照末次页表改动。`vector` 对应已引入延迟析构、仍用 Vec 存放可分配页的 `cb5adf1`。`after` 在页描述符里链接同一类型的可用页。探索实验识别出两次可重复的 Vec 扩容，正式复测前固定位置为高频图的入口 955、批次 196，以及冷热切换图的入口 1,009、批次 320。两版本的全部入口逐项核对批号和工作计数。未插桩的 `batch_us` 是该批次的中位数，`nearby_max_us` 是前一批至后五批共七批的最大耗时再取中位数。其余列来自另起进程的双时钟探针。显式挑选的慢点仅用于定位问题，全分布效果另看主实验。

本轮 Callgrind 采用原始 `summary` 记录，对应注释文本中的 PROGRAM TOTALS。原先的 `totals` 汇总各函数，本机 18 次的指令数均比全局记录少 2 条。首版复现工具保留原有读取方式。

## 首版实验与通用跨语言工具

首版报告对应 `9725865`。下方的 `tools/build.py` 会构建当前检出的代码，若要重建首版二进制请切换到相应历史版本的独立目录。

### 快速开始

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
