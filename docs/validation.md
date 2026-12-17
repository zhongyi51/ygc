# ygc 0.1 验证记录

本文记录 0.1 线程本地收集器，测试现位于 [local/tests](../local/tests)。0.2 的双后端验证和对照见[特性实验](features.zh-CN.md)。

本轮运行时代码为 `ce91f2b178137479f7f9d9b4c922a7b76f319e8f`。在 Linux x86-64 上用 rustc 1.89.0 和 nightly-2025-09-15（rustc 1.92.0-nightly，52618eb33）做了本地验证。下表各行会重复执行一部分测试，用于覆盖不同编译配置。新增写屏障枚举测试的版本为 `35c4394`。没有在远程执行 GitHub Actions。

| 验证路径 | 结果 |
| --- | --- |
| 稳定版默认 `cargo test --workspace` | 76 通过，含文档测试 |
| 稳定版 `derive serde profile unstable-config` | debug 和 release 各 103 通过 |
| 上一行再启用 `concurrent` | debug 和 release 各 117 通过 |
| Nightly 全功能 | 123 通过，含宽指针和非定长类型 |
| 解释器 | 稳定版、nightly 和 Miri 各通过 1 项，每次递归调用中强制全收 |
| 上游发布包 | 14 个原始集成测试文件，稳定版 20 项、nightly 25 项通过 |
| 兼容性和静态检查 | Rust 2024 独立项目将依赖改名为 `gc`，编译运行通过。无默认特性和仅并发特性均可构建。格式、Clippy 和 rustdoc 警告检查通过 |
| Miri 严格指针来源、符号化对齐 | 默认借用模型和 Tree Borrows 各 118 项通过，5 项跳过 |
| Miri 关闭 `nightly` 特性的额外覆盖 | 装箱转移、裸指针和分代测试共 18 项通过 |
| AddressSanitizer 和 LeakSanitizer | release 全功能 107 项原生测试通过，三个随机模型各用 1,024 个种子，无内存错误或泄漏报告 |
| ThreadSanitizer | 重新编译标准库，27 项通过。其中有 5 项内部测试、1 项小图穷举测试、10 项并发测试、4 项可达性测试和 7 项清扫测试。随机模型各用 128 个种子，未报告数据竞争 |
| Valgrind 3.24 Memcheck | 5 次独立运行均为 0 错误，确定、间接和可能丢失均为 0 字节 |
| 分析工具 | 9 项单元测试覆盖整进程分层配对重采样、零事件、同批多次回收、累计计时、尾部分组、双时钟配对、占比、回收工作对齐和独立应用批次的位置匹配 |

Miri 中五个大规模测试由原生运行覆盖，包括长时间自动调度、自动调度与随机改图、大图从频繁修改切到稳定只读、快照和整批晋升交错、页 ID 表收缩。其余部分测试使用较短的链和较少的随机步数。小图枚举在每种模式下抽取 4 个组合，单独用两种借用模型跑过，计入上表。Miri 不运行过程宏 crate 自身的文档测试，宏展开后的代码在集成测试中执行。编译失败用例覆盖跨线程传递、短生命周期和自定义析构冲突。

## 随机可达性和压力测试

[随机模型](../local/tests/oracle.rs)使用独立整数邻接表，模拟外部根增删、普通借用、改边、移出、直接借用写入、交换和裸指针转交。模型不读取堆的判活位图或后台快照。

| 模型 | 种子 | 每种子步数 | 检查条件 |
| --- | ---: | ---: | --- |
| 显式小回收与全收 | 65,536 | 6,000 | 核对实际终结集合、保留目标和存活计数 |
| 本地增量标记 | 65,536 | 4,000 | 允许浮动垃圾，检查每个外部根和所有保留对象出边的目标 |
| 后台标记 | 4,096 | 3,200 | 交错改变根和边、推进切片、取消任务、切换模式、收年轻代和强制全收，验证保留图闭合 |

本地两个模型合计 655,360,000 步，与额外的 12,000 节点强连通图、80,000 步自动收集压力测试一起完成。并发模型另有 13,107,200 步。这是操作序列长度，只有部分步骤触发回收。同一随机种子的操作序列可复现，后台完成时点仍取决于调度。

[写屏障模型](../local/tests/barrier_model.rs)还枚举了三个老对象各有一条可空出边的 64 种图。非空外部根集合和其中一个源节点有 12 种选法。把源节点的边移到先扫描的页，再清空原边，同时让另一个老宿主指向新分配的自环。在本地标记、部分捕获、提交后台任务的三个独立线程堆上分别使用 `set_edge` 和 `borrow_mut`。总共 4,608 个组合，每个都经过小回收和两次增量推进至完成。检查存活图闭合、普通借用仍然有效、全收后终结集合精确，以及清空后页占用为零。后台提交路径允许按实际调度回退，本模型不穷举线程调度。

- [并发](../local/tests/concurrent.rs)检查缓存失效、旧任务与 ID 复用、写借用跨轮、捕获 panic、复活、小回收和线程结束。`Rc` 与线程 ID 检查用户代码只由原线程执行。16,384 节点长链和 512 个反复更新的槽在 96 轮中与保守晋升、大页回收交错。[内部测试](../src/gc/concurrent.rs)分别强制验证结果合并和原地重放。对实际线程的进度不假定固定时序。
- [分批析构](../local/tests/sweep.rs)检查死亡槽隔离、待析构期间的写入、交错填满与复用多种类型的可用页链、页索引更新、强制排空、复活和 panic 恢复。[终结证明](../local/tests/finalizer_proof.rs)覆盖多变体枚举、手写实现、类型擦除和普通析构。[复活测试](../local/tests/resurrection.rs)覆盖终结器添加新根和改写原图。
- [年轻代](../local/tests/nursery.rs)覆盖两次存活测试之间的跨代边、策略切换、存活反馈、过量脏源和保守晋升上限。[基础分代测试](../local/tests/generations.rs)覆盖 128 KiB 线程栈上的 200,000 节点深链、超大对象、零大小类型、4,096 字节对齐、嵌套单元迁移和守卫投影。
- [增量测试](../local/tests/incremental.rs)包含宽根集合取消后再入队、白目标转移、读写借用跨越切片、短时间目标和标记异常恢复。

## 复现命令

从仓库根目录执行。兼容包的 `--all-features` 含 nightly 专用功能。主包的全部特性可用稳定版编译。

```sh
validation/check.sh
python3 validation/upstream.py
python3 benchmarks/tools/test_evolution.py
YGC_ORACLE_SEEDS=65536 cargo test --manifest-path local/Cargo.toml --locked --release --features "derive serde profile unstable-config" --test oracle
YGC_ORACLE_SEEDS=4096 cargo test --manifest-path local/Cargo.toml --locked --release --features "derive serde profile unstable-config concurrent" --test oracle concurrent_cached
rustup toolchain install nightly-2025-09-15 --profile minimal --component miri,rust-src
cargo +nightly-2025-09-15 test --manifest-path local/Cargo.toml --locked --workspace --all-features
cargo +nightly-2025-09-15 test --locked --example interpreter
RUSTUP_TOOLCHAIN=nightly-2025-09-15 python3 validation/upstream.py --nightly
RUSTUP_TOOLCHAIN=nightly-2025-09-15 validation/miri.sh

RUSTFLAGS="-Zsanitizer=address -Cforce-frame-pointers=yes" \
  ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 CARGO_TARGET_DIR=target/asan YGC_ORACLE_SEEDS=1024 \
  cargo +nightly-2025-09-15 test --manifest-path local/Cargo.toml --locked --release --workspace --all-features \
  --target x86_64-unknown-linux-gnu --tests

RUSTFLAGS="-Zsanitizer=thread -Cforce-frame-pointers=yes" \
  TSAN_OPTIONS=halt_on_error=1 CARGO_TARGET_DIR=target/tsan YGC_ORACLE_SEEDS=128 \
  cargo +nightly-2025-09-15 test --manifest-path local/Cargo.toml --locked -Zbuild-std --target x86_64-unknown-linux-gnu \
  --all-features --lib --test concurrent --test oracle --test sweep --test barrier_model
```

首次运行时，LeakSanitizer 在受限环境中无法检查进程线程，退出时报告工具故障。上表记录的是同一套二进制在允许线程检查的环境中重新完整运行的结果。Memcheck 需要与 glibc 匹配的调试符号。本机使用 Debian 的 `libc6-dbg 2.41-12+deb13u4`。每次进程退出时仍有 456 字节可达，栈位于 Rust 标准库 `std::sys::pal::unix::stack_overflow::thread_info`。Valgrind 没有将其标为丢失。

```sh
cd benchmarks
python3 tools/evolution.py build --current-only --worker
for job in "after vm 65536" "after graph-hot 32768" "after graph-shift 65536" "worker ast 262144" "worker graph-hot 32768"
do
  set -- $job
  BENCH_WORKER=1 valgrind --tool=memcheck --leak-check=full --show-leak-kinds=all \
    --errors-for-leak-kinds=definite,indirect,possible --error-exitcode=99 \
    "tmp/evolution/bin/$1" "$2" "$3" 512 0 auto
done
```

`BENCH_WORKER` 仅由 worker 构建读取。图校验和、逐次停顿和基准复现另见[实验说明](../benchmarks/README.md)。

## 安全边界

测试不能证明所有执行路径正确。没有独立审计、形式化证明、所有架构覆盖或对任意第三方 `unsafe Trace` 实现的保证。ASan 未重新编译整个标准库。强制中止、内存耗尽以及违反契约的手写实现均超出保证范围。线程退出时仍有 TLS 根、终结器失败或线程正在展开时可能保留页面。生产使用前应审查应用的终结器、内存增长和长尾暂停。
