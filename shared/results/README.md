# 实验数据索引

先读[实测与选型](../docs/performance.zh-CN.md)和[复现方法](../lab/README.md)。实验程序见 [lab](../lab/src/main.rs)，校验模型见 [oracle.py](../tools/oracle.py)。全部结果来自同一台 Linux x86-64 测试机。前七个计时项目合计 9,602 个新进程，覆盖 798 个实验组次。不同批次包含相同配置，统计时分开处理。保留了所有预定配置，包括变慢或结果不明确的配置。

| 目录 | 观测单位 | 说明 |
| --- | --- | --- |
| [主实验](summary.csv) | 393 组，5,147 个进程 | 八组同步、异步、跨语言实验，可用[离线交互页](../docs/performance.html)筛选 |
| [repeat](repeat/summary.csv) | 69 组，759 个进程 | 复测 53 组，等量解释器 16 组，另附两轮方向[对照](repeat/comparison.csv) |
| [large](large/summary.csv) | 14 组，154 个进程 | 预先进入老代的常驻图、不同分片大小 |
| [layout](layout/summary.csv) | 10 组，110 个进程 | 任务拥有固定表时的三种布局，同一次编译与同一轮配对 |
| [arrivals](arrivals/summary.csv) | 84 组，924 个进程 | 四档突发输入速率，各 2,048 个请求 |
| [flow](flow/summary.csv) | 78 组，858 个进程 | 同一构建中切换广播、分批通知和入口许可，包含所有排队时间 |
| [current](current/summary.csv) | 150 组，1,650 个进程 | 最终运行时复测解释器、改图、共享、固定输入的请求和隔离堆 |
| [steady](steady/summary.csv) | 12 个持续运行的进程 | 每个进程 128 个窗口，末尾显式排空一次。另附 12 个窗口原表 |
| [retention](retention/summary.csv) | 15 个持续运行的进程 | 仅在最终回收之后检查 glibc 归还空间前后的常驻内存 |
| [profile](profile/threads.csv) | 9 种工作负载，各 5 个进程 | CPU 时钟、PC 采样。该目录还有独立的 Callgrind 与 Memcheck 结果 |

[主实验环境](environment.txt) · [第一轮复测](repeat/environment.txt) · [各补充实验的构建摘要](supplements.txt) · [最终版复测](current/environment.txt)

## 查看分组与时间

主实验和六组补充计时实验均附 `summary.csv`、`paired.csv`、`tails.csv` 和 `processes.jsonl.gz`。最后一份每行一个进程，包含单独分位数、运行顺序和校验值，去掉了逐批次的长数组。带完整数组的两份原始样本包单独提供。原始采样记录时间通常以纳秒为单位，汇总表的单位由后缀指定。CSV 空白代表不适用或缺少有效观测，不能当作零。

- `suite` 是实验组，`case` 是工作负载，`mode` 是执行方式，`engine` 是收集策略，`workers` 是应用线程数。策略对照与每个场景的操作数见[实验说明](../lab/README.md)。
- `count` 是工作总量，`batch_size` 是每批操作数，`tasks` 是任务总数，`warm` 是每轮预热操作数。`limit_kib` 是软阈值，仅在采用背压时有效。输入速率组还按 `offer_rps` 分组。
- `wall_ms` 是业务墙钟，`drain_ms` 是结束后强制回收的墙钟，`total_ms` 是二者之和。`mops` 是每秒百万操作数，分母含排空。大图和布局组将 `setup_ms` 单列，`with_setup_ms` 包含建图。每个指标分别取各进程的中位数。
- `cpu_ms` 是计时区间内所有线程消耗的进程 CPU 时间。`process_cpu_us` 和 `rss_mib` 是整个进程的 CPU 时间与峰值常驻内存，包含预热和启动。`throttled_runs` 是发生同 cgroup 限流的进程数。
- `batch` 是业务计算，`resume` 是等待恢复，`round` 是两者在同一次观测内的总和。`driver` 是投递迟到，`queue` 是实际投递到开始处理。`deadline` 在请求实验中是从计划到达至响应完成的时长，其他异步实验中是独立探针从计划投递到处理开始的时长。
- `*_p99_us` 是每进程最近秩 p99 的中位数，`*_p999_us` 是 p99.9 的中位数，`*_max_us` 是每进程最大值的中位数。`*_n` 是组内样本合计。`*_gt10ms_pct` 是各进程超过 10 ms 的比例的中位数。
- `paired.csv` 的 `test` 和 `reference` 依次编码负载、执行方式、应用线程数、策略与软阈值。比值小于 1 表示 test 的相应指标更低。区间用 `_lo` 和 `_hi` 表示。不同调用总量下的耗时和 CPU 按每步归一化。
- `tails.csv` 按同一次观测拆分最慢的 1%。`trace` 可取任务轮次、请求或探针三种序列。`median_tail_mean_us` 是各进程选中样本平均值的中位数。`*_pct` 为全部选中记录的耗时加权占比，不能解读为单个延迟分位数。

## 回收和剖析

- `reclaimed` 包括排空，`examined` 会重复统计多轮检查的同一对象。`edges` 只统计候选集合内部的边。`pending_mib` 和大图的 `end_live_mib` 对应业务结束且尚未执行最后一次强制回收时的快照。
- `pace_requests` 是实际提交的等待请求数，同一个任务轮次可能提交多次。`pace_calls` 指手工调用路径。`slices` 为已完成的老代分片数量。`max_slice_us` 和大图的 `max_slice_ms` 均来自单个进程的最长分片，`max_old_ms` 来自整个自动老代周期。
- [phases.csv](phases.csv) 将每个配置所有进程的接收与协调、采样与扫描、选根与传播、清扫四段时长分别累加再归一化。仅包含报告了相应阶段且总和非零的配置。`summary.csv` 中的各阶段比例则按进程中位数计算。两种统计都包括末尾回收。
- [threads.csv](profile/threads.csv) 按角色列出线程 CPU 时间、采样点数和超期次数。[hotspots.csv](profile/hotspots.csv) 是角色内部互斥分类，[sites.csv](profile/sites.csv) 列出同一位置命中两次以上的采样。不同角色的百分数分母不同。
- [callgrind.csv](profile/callgrind.csv) 和 [functions.csv](profile/functions.csv) 为模拟指令和函数排名。[memcheck.csv](profile/memcheck.csv) 记录退出时按 Valgrind 分类的字节数。

从 `shared/` 运行 `python3 tools/audit.py --deep` 核验数据，或在创建 tmp 目录后用 `python3 tools/audit.py --phases tmp/phases.csv` 单独重建阶段表。
