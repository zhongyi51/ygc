# 验证记录

运行时与计时负载固定在 `97258654f1ddb9889edbf1051d8da7aefc547f4a`。此后只补充了复测与报告工具、文档和测试规模开关，未改动库或计时负载。环境为 Linux x86-64，稳定版 rustc 1.89.0，nightly 使用 `nightly-2025-09-15`（rustc 1.92.0-nightly，52618eb33）。这是本地验证记录。附带的 GitHub Actions 工作流未在远程运行。

| 路径 | 本地结果 |
| --- | --- |
| 默认稳定版 `cargo test --workspace` | 70 通过 |
| 稳定版加 `derive serde profile unstable-config` | debug 和 release 各 78 通过，含文档测试 |
| Nightly `--workspace --all-features` | 84 通过，包括宽指针、强制转换、递归类型 |
| 解释器 `--examples` | 稳定版、nightly 和 Miri 各通过 1 项，在每次递归中全收 |
| 上游原始集成测试 | 发布版的 14 个文件未作修改，稳定版 20 项、nightly 25 项均通过 |
| Rust 2024 依赖别名 | 以 `gc` 为依赖名的独立客户端编译运行通过，启用 `deny(warnings)` |
| 格式、Clippy、文档 | `fmt --check`、稳定版 Clippy 和 rustdoc 拒绝警告，均通过 |
| 不开启任何默认功能 | `cargo check --locked --lib --no-default-features` 通过 |
| Miri，严格指针来源和符号化对齐 | 默认借用模型与 Tree Borrows 各 82 通过、2 跳过 |
| Miri，不开 `nightly` 功能的装箱和指针路径 | `generations`、`from_box`、`from_raw` 合计 17 通过 |
| AddressSanitizer 与 LeakSanitizer | release 全功能原生测试 68 通过，无报告。此命令不跑文档测试 |
| Valgrind 3.24 Memcheck | 下方四个工作负载均为 0 错误，0 字节确定、间接或可能丢失 |

测试计数随功能集和工具变化，多次运行同一测试不应相加。Miri 跳过 `automatic_incremental_cycles_make_progress` 和 `automatic_collections_interleaved_with_random_edits` 两个原生压力测试，缩小随机图和链深规模。Miri 不执行过程宏 crate 自身的文档测试，派生出的代码在集成测试里执行。编译失败用例检查跨线程传递、短生命周期和自定义析构冲突。

## 重点覆盖

- [可达性模型](../tests/oracle.rs) 不读取回收器位图。独立的编号邻接表模拟删除外部根、普通借用、修改边、移出、直接借用写入、交换及裸指针转交。24 个种子各 6,000 次变更，随机插入小回收或全收，逐轮核对精确终结集合和所有保留对象的边。
- 增量测试以 16 个种子各 4,000 步交错修改与小预算标记，允许浮动垃圾，但要求每个根存在、每个未释放对象的所有目标仍存在。另有 12,000 节点强连通图与 80,000 次随机修改的自动调度压力场景。
- [分代测试](../tests/generations.rs) 覆盖 128 KiB 线程栈上 200,000 个 GC 节点的深链、超大对象、零大小类型、4,096 字节对齐、页回收、嵌套单元在不同宿主间迁移、投影写守卫、线程退出和脏源去重。
- [增量测试](../tests/incremental.rs) 含未扫描节点向已扫描节点移边、快照后分配、多轮小回收、读写借用跨越切片、强制取消和异常中断。
- [终结和异常](../tests/resurrection.rs) 覆盖终结器创建外部根、直接借用写入、原存活对象失去最后一个根却获得新依赖、字段终结期间的回边、递归进入、标记和析构 panic。
- [工作负载](../benchmarks/README.md) 有独立的整数参考模型，结束时对 Rust 堆强制全收并断言占用槽字节归零。统计值为零不能单独证明内存安全。

## 扩展压力与离线检查

- Release 下把两个随机模型各扩大到 65,536 个种子，分别 6,000 步与 4,000 步，合计 655,360,000 步。两个模型与额外的 80,000 步自动回收压力测试全部通过，测试执行时间 145.44 秒。相同种子会生成相同的伪随机操作序列。
- 另用 AddressSanitizer 和 LeakSanitizer 各覆盖 1,024 个种子的两个模型，原生全功能 68 项通过。两个模型各自也在更新测试规模开关后再次通过两种 Miri 借用模型。
- 从空 Cargo 缓存，使用 `cargo vendor` 收集锁文件涉及的 26 个依赖，启用 `CARGO_NET_OFFLINE=true`。稳定版检查、原始上游测试、README 示例、Rust 基准与计时探针编译均通过。重算所有 CSV 和离线报告的内容与随附文件一致。Node 脚本验证 2 组执行顺序、4 个负载和 5 个指标的 40 个组合，不涉及浏览器像素级渲染检查。

## 复现命令

从仓库根目录执行。需要 Rust、Clippy、rustfmt。运行稳定版时不要使用 `--all-features`，其中的 `nightly` 功能开启不稳定语言特性。

```sh
validation/check.sh
YGC_ORACLE_SEEDS=65536 cargo test --locked --release --features "derive serde profile unstable-config" --test oracle
python3 validation/upstream.py
rustup toolchain install nightly-2025-09-15 --profile minimal --component miri,rust-src
cargo +nightly-2025-09-15 test --locked --workspace --all-features
cargo +nightly-2025-09-15 test --locked --examples --all-features
RUSTUP_TOOLCHAIN=nightly-2025-09-15 python3 validation/upstream.py --nightly
RUSTUP_TOOLCHAIN=nightly-2025-09-15 validation/miri.sh

RUSTFLAGS="-Zsanitizer=address -Cforce-frame-pointers=yes" \
  ASAN_OPTIONS=detect_leaks=1 CARGO_TARGET_DIR=target/asan \
  cargo +nightly-2025-09-15 test --locked --release --workspace --all-features \
  --target x86_64-unknown-linux-gnu --tests
```

Memcheck 需要与系统 glibc 匹配的调试符号。本机使用 Debian 的 `libc6-dbg 2.41-12+deb13u4`，通过额外的调试信息目录提供，无需更改系统的 C 库。每个程序退出时仍有 456 字节可达，分配栈落在 Rust 标准库 `std::sys::pal::unix::stack_overflow::thread_info` 的树节点。Valgrind 未将其标为丢失。

```sh
cd benchmarks
python3 tools/build.py --rust-only
for job in "new graph-hot 32768" "new vm 65536" "by-ref graph-hot 32768" "new-array graph 32768"
do
  set -- $job
  valgrind --tool=memcheck --leak-check=full --show-leak-kinds=all \
    --errors-for-leak-kinds=definite,indirect,possible --error-exitcode=99 \
    "bin/$1" "$2" "$3" 512 0 auto
done
```

## 仍有风险

这些测试不是形式证明。未验证所有平台、编译器和第三方 `unsafe Trace` 实现。Miri 探索的是实际执行路径，ASan 没有重新编译整个标准库。强制中止、内存耗尽、恶意或违反契约的手写实现不在保证之内。线程退出仍有 TLS 根、终结器异常或线程正在展开时，可能有意保留页面。生产使用前应对应用自己的终结器、内存增长和长尾暂停做独立审查。
