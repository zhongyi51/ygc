# 如何复现共享堆实验

本目录是隔离的基准工作区。所有命令从 `shared/` 运行。基准使用仓库根目录的主包、上游 gc 依赖和 `benchmarks/` 中的跨语言程序。程序只做本地计算，异步等待由 Tokio 计时器模拟。

## 锁和调度

比较多种共享堆、借用策略和 Tokio 原语时，请从仓库根目录按[独立版本构建步骤](../../validation/ownership/README.md)操作。只想复现协作调度现象，可以在 `shared/` 下运行 `cargo run --manifest-path lab/Cargo.toml --locked --release --example cooperation`。它记录单个任务完成无争用读写需要的轮询次数。

## 先运行小规模检查

使用 Linux、Rust 1.89、C 编译器、Python 3.11+ 和 util-linux 的 `taskset`。Python 脚本不需要第三方包，请保留断言。不要给实验设置额外的 `CARGO_TARGET_DIR`。构建时需要 Cargo 依赖，离线包已经附带依赖。

```bash
cd shared
tools/check.sh
tools/build.sh
mkdir -p tmp/quick
python3 tools/measure.py tokio --quick --reps 1 --out tmp/quick/tokio.jsonl.gz
python3 tools/measure.py share --quick --reps 1 --out tmp/quick/share.jsonl.gz
python3 tools/measure.py service --quick --reps 1 --out tmp/quick/service.jsonl.gz
python3 tools/analyze.py tmp/quick --suites tokio share service --out tmp/check
```

按特性分别编译独立二进制，互不链接其他收集器。运行 `tools/build.sh shared` 可只构建新版本。使用 `--cases vm graph-hot` 和 `--engines inline bg paced-slice` 缩小范围。快速检查只用于验证程序，不能与正式数据混合。

## 完整运行

先用 `taskset -pc $$` 确认机器允许的逻辑 CPU。以下按测试机的编号举例，驱动器用 0 号，普通实验用 1 到 4 号，单核实验用 2 号。机器总配额为四个核，线程并未独占物理核。跨语言组还需要 JDK 21、Go、Node.js。具体版本、二进制校验值及内核信息在 [environment.txt](../results/environment.txt)。

```bash
tools/build.sh
tools/build-cross.sh
SEED=20261218 taskset -c 0 tools/run-study.sh tmp/run 1-4 2
python3 tools/analyze.py tmp/run --published --out tmp/output
python3 tools/report.py tmp/output tmp/output/performance.html
```

只测 Rust 可以在最后的 CPU 编号后面加 `tokio share service isolation sync scale pressure`，分析时将 `--published` 换成 `--suites` 和相同的组名。若使用 `REPS` 改变轮数，也去掉 `--published`。交互报告使用全部实验组和奇数个完整重复。正式测量逐个进程串行运行，预留至少 1 GiB 日志空间。不要同时跑其他压测、采样或编译。

如果只想重算随源码提供的每进程数据，无须启动任何受测程序。

```bash
python3 tools/analyze.py results --from-processes --published --out tmp/rebuilt
cmp results/summary.csv tmp/rebuilt/summary.csv
cmp results/paired.csv tmp/rebuilt/paired.csv
python3 tools/report.py results tmp/rebuilt/performance.html
```

原始样本包中 `primary/` 下各组都有独立的 gzip JSON Lines 文件。将上面完整运行命令中的 `tmp/run` 指向该目录即可重新核对逐批次结果、分位数和配对区间。预生成的 `processes.jsonl.gz` 已删除长数组，只可重算进程间汇总。

## 组别和时间定义

| 参数 | 实验和边界 | 组数 × 每组进程 |
| --- | --- | ---: |
| `tokio` | 16 个任务，各自持有解释器或可变图，每批 128 步 | 78 × 15 |
| `share` | 有界通道传递、共享图交换、一次性初始化的闭包回边 | 72 × 15 |
| `service` | 固定输入速度的突发请求，2,048 个任务，含纯定时器对照 | 36 × 11 |
| `isolation` | 可均分的 24 个任务，3 或 4 条线程各自持有本地堆，对照同数工作线程的共享堆 | 60 × 11 |
| `sync` | 单一应用线程，所有线程合用四核配额，每批 256 步 | 56 × 15 |
| `one` | 所有语言的进程及其辅助线程都绑一个逻辑 CPU，每批 512 步 | 27 × 11 |
| `scale` | 1、2、3、4 个 Tokio 工作线程，另有一个 GC 线程 | 36 × 11 |
| `pressure` | 512 KiB、2 MiB、4 MiB、8 MiB 的异步积压软阈值，加无背压及手动背压对照 | 28 × 11 |

`upstream` 编译 crates.io 的 gc 0.5.1，`local` 和 `shared` 分别通过 [ygc](../../README.md) 编译本地堆和开启 Tokio 的共享堆。单独切换 `concurrent` 的同步基准见[双后端对照](../../docs/features.zh-CN.md)。旧表中的 `tls` 来自 [0.1 兼容包](https://github.com/zhongyi51/ygc/tree/0f20bf1603bd947b7c0cbecd7330c916a6d35a2f/local)，旧的 `facade` 构建选项也仅在该提交中可用。线程本地堆只能在所属线程使用。`local` 在 Tokio 当前线程运行时里使用 LocalSet，`shards` 每个线程各有一个 LocalSet 和一个堆。`multi` 使用多线程运行时，默认 3 个工作线程。所有实验组保持 CPU 集合中的工作线程、驱动线程和 GC 线程共享资源。

| 参数 | 新版调度 |
| --- | --- |
| `inline` | 由触发分配的线程同步回收 |
| `bg`、`budget`、`pace` | 单后台，分别为无背压、用 `budgeted` 包裹任务、每批执行 `pace().await` |
| `sliced`、`paced-slice` | 单后台老代分片，后者用 `budgeted` |
| `overlap`、`dual` | 两个后台线程并行收集不同代，后者用 `budgeted` |
| `clock` | 纯计时对照，无受管分配 |

- 受测进程启动并预热后计时，同步运行 3 轮预热，Tokio 运行 1 轮。各自以一次全量回收结束预热。总耗时是业务墙钟与最后一次全量回收耗时之和。单独保留 `wall_ms`、`drain_ms`，从而避免只把回收工作推迟就获得好成绩。Rust 的 `cpu_ms` 覆盖同一计时窗口的所有线程。操作系统 `wait4` 给出的最大 RSS 和 `process_cpu_us` 包含进程启动与预热。
- 常规异步实验的 `round` 含一次业务批次 `batch` 和等待恢复 `resume`，后者可能包含让出、背压或通道往返。独立线程每 200 µs 绝对定时投递一个探针，记录实际发送到接收的 `queue`，以及计划时间到接收的 `deadline`。发送线程的迟到记为 `driver`。延迟时继续补发，保持原计划。分堆实验不放探针。
- `service` 的每个任务是一次完整请求。每 2.56 ms 到达 16 份，目标速率 6,250 请求/秒。每份运行 512 次解释器调用或 192 次共享图操作，分成两段，中间等待 1 ms 的 Tokio 定时器。此时 `deadline = driver + queue + round` 为端到端响应时间，`round = batch + resume`，其中 `batch` 合并两段计算。每份请求按处理完成时刻计时，不含最后汇总结果与全量回收。计时对照也会创建任务和等待定时器。调度粒度可能使实际等待超过 1 ms。
- `isolation` 分堆组在多个应用线程间同时启动测量并并行排空所有堆。只有纯数字结果参与跨线程合并。包含必要的同步开销，不支持把同一张共享图切成几份来替代共享堆。
- `one` 复用 [Go](../../benchmarks/bench.go)、[Java](../../benchmarks/Bench.java)、[JavaScript](../../benchmarks/bench.js) 的同义程序。Go 设置 GOMAXPROCS=1 和 GOGC=100。Java 使用 G1 和分代 ZGC，`-Xms32m -Xmx128m -Xbatch -XX:ActiveProcessorCount=1`。Node 允许显式 GC，老代上限 128 MiB。各语言的对象大小、堆策略、JIT 和强制回收语义不同，结果反映整段程序的成本。

## 工作负载

具体操作数、阈值和预热量以 [measure.py](../tools/measure.py) 的 `jobs` 为准。所有分支有独立的 [Python 整数模型](../tools/oracle.py) 和回收数量校验。

- [解释器](src/work.rs)执行短字节码。每 16 次保留一个闭包，每 32 次尝试调用先前保留的闭包。`vm` 每次分配两个构成环的帧，`vm-borrow` 让未逃逸的 15/16 次调用直接借用栈上的局部值。后缀 `-once` 将回边改为 OnceLock。`vm-send` 按批通过容量 8 的有界通道把闭包交给独立求值任务，等待回传并核对结果。
- `graph` 每步建立两个四出度节点，形成临时环，遍历六跳，每 8 步改写一条保留边，另每 64 步改写一条图内边。`graph-hot` 每步都改保留边，`graph-cold` 每个序列只在起点改保留边。同步组有 16,384 个锚点，异步组每个任务有 1,024 个。`-inline` 用内联定长数组存四条边。
- `hub` 的所有任务共享同一张 16,384 节点图，每步在 64 个槽位之一交换一对带环节点。三种邻接表布局分别用 Vec、定长数组、OnceLock，最后一种仍需要可写交换槽。除遍历校验值外，还检查交换前后编号之和，记录跨任务交换比例。
- `ast` 在长期保留的 65,535 个节点间借用遍历，每次求值另建临时帧。

## 统计与剖析

每组每轮启动新进程，使用固定种子打乱同组内所有配置的顺序。每个进程独立求最近秩分位数，跨进程取中位数。`*_n` 为总样本数。单一进程内有大量相关样本，不能把它们当作独立重复。低频的老代样本很少时，p99 可能就是最大值。阶段计时包含末尾回收，后台执行可以与业务重叠，不能解释为所有应用线程暂停时间。

`paired.csv` 的 `test/reference` 在每个随机区组内先做比值，最后取中位数和百分位 bootstrap 的 95% 区间。对于 11、15 个样本的中位数，用二项分布精确求 bootstrap 分位数所在的次序统计量，无需模拟。跨不同总操作数比较时，墙钟和 CPU 按每步归一化。未做多重比较校正，区间只描述这台机器的重复测量。总耗时之比越小越好，加速倍数取其倒数。

CPU 归因与正式计时分开，以下命令依赖 Valgrind、binutils 和可用的 glibc 调试符号。

```bash
python3 tools/profile.py tmp/cg --results tmp/profile
python3 tools/profile.py tmp/mem --results tmp/profile --memcheck
python3 tools/sample.py tmp/pc --cpus 1-4 --results tmp/profile --runs 5
```

- Callgrind 在 32,768 步上模拟指令、缓存和分支。它包含程序启动、不预热，异步共享图用单线程 LocalSet，不采集探针。仅比较相同操作下的指令量。额外的 `--prototype PATH` 接收早期版本 `fbc491e` 的 `shared/lab/target/bin/shared`，只测解释器和普通图。运行 `tools/build.sh shared` 可在该提交上构建此基线。
- Memcheck 将明确丢失和间接丢失计作错误。同时记录可能丢失和退出时仍可达的内存。进程级 GC 不销毁全局缓存与等待中的后台线程。
- 采样器只链接进测量用二进制，限定 Linux x86-64。每条线程使用 CPU 时钟与 SIGPROF。信号处理程序仅向预分配空间记录程序计数器。测量结束才用 ELF 和 DWARF 解码。可通过 `--debug PATH` 指向含 `.build-id` 的调试符号目录。五轮使用不同周期，按线程角色合并。线程比例来自 CPU 时钟，热点比例来自该角色收到的采样点，内联调用按首个匹配分类。工具不能给出硬件缓存计数，也不能从采样比例反推单个函数的绝对耗时。

## 独立复测和补充实验

先跑主实验。下面的 `tmp/output` 应使用本机的结果和二进制校验值。各命令串行执行。没有 `--quick` 的结果才能用来比较。

```bash
cp tmp/run/environment.txt tmp/output/
taskset -c 0 python3 tools/replicate.py tmp/repeat --reference tmp/output --out tmp/output/repeat --cpus 1-4
taskset -c 0 python3 tools/arrivals.py tmp/arrivals --results tmp/output/arrivals --cpus 1-4
taskset -c 0 python3 tools/large.py tmp/large --results tmp/output/large --cpus 1-4
taskset -c 0 python3 tools/steady.py tmp/output/steady --cpus 1-4 --windows 128 --engines paced-slice budget dual
```

- `replicate.py` 在开始时核对共享版、本地版和 RSS 启动器的 SHA-256。选取同一程序的 53 组 Tokio 配置重新打乱顺序，分别运行 11 个新进程。另有 16 组 `fixed` 实验，把所有解释器分支统一为 1,048,576 次调用、每批 128 次。这样可以直接配对比较两种捕获策略和两种回边布局。初次和复测各给一个区间，不合并样本。
- `arrivals.py` 在三工作线程上测 3,125、6,250、12,500 和 25,000 请求/秒。使用额外的 `arrivals` 特性读取批次间隔并回显，用相同处理代码核验每个响应。每一条件有 2,048 个请求，速率越高，输入持续时间越短。它提供定长过载实验，不能证明可以长期维持相同吞吐。
- `large.py` 使用相同定长四边高频改图逻辑，预先让 16 个任务建图并显式收集一次。确认 262,144 或 1,048,576 个常驻节点和精确的四倍边数后，才开始计时。每个进程再改图 1,048,576 步。建图单列，工作和最终排空单列，峰值内存包含建图。默认老代分片 8,192 行，并试验 2,048 与 32,768 行的调度效果。使用 `--quick --reps 1` 可验证缩小规模的运行。
- `steady.py` 每种负载使用一个持续运行的进程，16 个任务、3 个 Tokio 工作线程。各窗口使用相同输入，图和解释器的任务在窗口边界换代，共享图的底图与交换槽保留到最后。只有结束时调用一次 `collect_async`。每任务附加一个带资源析构计数的对象。脚本逐窗口核对整数模型，末尾核对析构、分配和回收数量。每个窗口末从 Linux `/proc/self/status` 读取当前和历史高水位 RSS。峰值积压和存活字节取样离散，可能遗漏瞬时峰值。该实验不记录逐批次延迟。
- 复测、不同速率和大图脚本均可加 `--analyze` 只处理原始记录，复测时用 `--reference results` 指向配套主数据。用 `python3 tools/sample.py PATH --cpus 1-4 --analyze --results tmp/pc-summary` 可以直接利用采样点和配套的内联符号映射重新分类，无须重建二进制。

## 从原始观测重算结果

将两份原始样本包解压到同一个目录后，可以只用 Python 核对时间表、最慢的样本、持续分配窗口和采样点。脚本将输出放在临时目录，逐项对比随源码提供的结果。进程文件解压后比较，忽略 gzip 封装时间。若有 Valgrind 的 `callgrind_annotate`，脚本还会核对 Callgrind 结果，显式选择该组时必须有这个命令。整个过程不执行 Rust 基准。

```bash
python3 tools/replay.py tmp/raw
python3 tools/replay.py tmp/raw --studies current flow layout
```

只下载主实验时使用 `--studies primary`。这一步还会重建并逐字节比较主实验交互页。只下载补充包时可以选择 `repeat current arrivals flow large layout steady retention pc memcheck callgrind` 中任意一组或多组。

## 核对最慢的样本

随源码发布的进程记录不带逐批次观测。将两份原始样本包解压到同一个目录，以下命令假定各组位于 `tmp/raw/` 下。对每个进程的每条序列各自选出最慢的 1%，向上取整，边界相同的观测保留输入顺序。先在同一条记录里核对各组成部分之和，再累加每个配置里入选的总时间。各部分占比因此按耗时加权。单独的平均值列则先在每个进程内求均值，再跨进程取中位数。

```bash
python3 tools/tails.py tmp/raw/primary --out tmp/tails.csv
python3 tools/tails.py tmp/raw/repeat --suites tokio share fixed --out tmp/repeat-tails.csv
python3 tools/tails.py tmp/raw/large --suites large --out tmp/large-tails.csv
python3 tools/tails.py tmp/raw/arrivals --suites arrivals --out tmp/arrivals-tails.csv
```

`response` 使用同一份请求的投递、排队、计算和等待恢复。`round` 使用同一个任务轮次的计算和恢复。`probe` 来自独立的定时投递线程，仅拆分投递和排队。等待恢复同时受调度、通道或背压影响，不能再根据这些数据把它们完全分开。

不使用原始样本也可验证随源码发布的[进程表](../results/README.md)。`python3 tools/audit.py` 从进程级记录重算主实验和补充实验的中位数、配对区间与主实验回收阶段占比，再检查各窗口及采样计数。加上 `--deep` 后重新计算输入的独立整数模型。单个进程内的分位数、逐条时间对齐和采样点的符号化需要前面介绍的原始样本。

复核剖析数据可在补充原始样本包上运行以下命令。前两条使用已有的日志，最后一条还需要 `callgrind_annotate`，`--prototype` 在只读分析时只用来选取相应的已记录文件。

```bash
python3 tools/sample.py tmp/raw/pc --cpus 1-4 --analyze --results tmp/pc
python3 tools/profile.py tmp/raw/memcheck --memcheck --analyze --results tmp/profile
python3 tools/profile.py tmp/raw/callgrind --analyze --prototype fbc491e --results tmp/profile
```

## 最终版的专项复测

主实验与第一轮复测使用运行时 `7abb229`。补充大图、连续窗口、第一轮速率扫描和 CPU 采样工具见 `e7e1c33`。提交 `3797fe9` 起，背压等待者改为按积压量分批通知，默认每组 16 项。使用以下命令单独核验这一版本。不要把不同构建的进程混入同一组。

```bash
tools/build.sh
taskset -c 0 python3 tools/large.py tmp/layout --layouts --results tmp/output/layout --cpus 1-4
taskset -c 0 python3 tools/arrivals.py tmp/flow --flow --results tmp/output/flow --cpus 1-4
taskset -c 0 python3 tools/replicate.py tmp/current --current --seed 19731 --reference results --out tmp/output/current --cpus 1-4
python3 tools/tails.py tmp/layout --suites layout --out tmp/output/layout/tails.csv
python3 tools/tails.py tmp/flow --suites flow --out tmp/output/flow/tails.csv
python3 tools/tails.py tmp/current --suites tokio share fixed service isolation --out tmp/output/current/tails.csv
```

- `--layouts` 使用同一二进制和同一份三工作线程调度代码。普通 `paced-slice` 和 `dual` 为全托管控制，带 `indexed-` 前缀的版本只对每步的两个临时节点分配受管记录，`native` 表示将临时节点对也内联到表中。三者都执行最终的全量检查，最后一种在空堆上执行。保持每步的编号、四出度、回边、改写和六跳遍历语义一致。新表只适合每个任务独自拥有固定常驻表的情况。见[布局](src/large/indexed.rs)。
- 不加 `--flow` 的速率组显式使用 `usize::MAX` 重现广播。加 `--flow` 的组在相同二进制内改变通知和入口参数。每份请求依然使用同一条时间线，未丢弃请求。入口许可在创建任务之前申请，处理完成时归还。等待许可计入 `queue`。测试使用无界的测量队列来保留到达时间，真实服务应另行限制排队数量、考虑超时和拒绝策略。见[示例](../examples/bounded_service.rs)。
- `--current` 明确比较不同构建，记录本次二进制摘要。复用 69 组核心配置并补充 21 组多线程请求、60 组隔离堆对照。各配置在各自的版本内配对，`comparison.csv` 并列显示两次实验的相对效果。该文件不能解释为按进程直接配对两个版本。
- 给三种命令加 `--analyze` 可以在已有原始样本上重算，无须 Cargo。窗口实验也可以用 `python3 tools/steady.py results/steady --analyze --cpus 1-4 --engines paced-slice budget dual` 重新校验，命令会重新生成该目录的汇总表。Linux 的 VmHWM 可能略低于前面窗口的 VmRSS 读数，汇总表分别列出末次 VmHWM 和全程两项的最大读数。

| 速率对照策略 | 配置 |
| --- | --- |
| `broadcast` | 老代分片加任务背压，每次全部通知 |
| `paced-slice` | 相同策略，采用本版默认的分组通知 |
| `wake-4`、`wake-64` | 只在全帧解释器上改变分组上限 |
| `gate-64`、`broadcast-64` | 分组或广播通知，应用另外限制最多 64 个请求同时在途 |
| `bg`、`bg-64` | 普通单后台，不启用任务背压，后者另外限制同时在途数目 |

### 排空后的分配器检查

运行新实验需要 Linux、glibc 2.33 及以上和默认系统分配器。需要能够读取本进程的 `/proc/self/smaps_rollup`。独立诊断二进制只在最后一个窗口排空后调用一次 `malloc_trim(0)`。报告操作前后的 RSS、匿名常驻内存、`mallinfo2` 分配器计数以及操作自身时长。受管记录、收集器自己的缓冲区、分配器的空闲块和进程全部映射属于不同统计口径。

```bash
taskset -c 0 python3 tools/retention.py tmp/retention --cpus 1-4 --results tmp/output/retention
python3 tools/retention.py tmp/retention --cpus 1-4 --analyze --results tmp/rebuilt/retention
```

普通应用和其他计时实验没有加载这项诊断。调用会作用于整个进程，可能涉及多个分配器锁和系统调用。
