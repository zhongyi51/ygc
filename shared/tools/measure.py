#!/usr/bin/env python3
"""Pinned fresh-process, shuffled, paired repetitions. No third-party packages."""

import argparse
import gzip
import json
import os
import random
import subprocess
import time
from dataclasses import asdict, dataclass, replace
from pathlib import Path

from oracle import allocations, expected, family

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "lab/target/bin"
EXTERNAL = ("go", "g1", "zgc", "v8")
SERIES = ("batch", "resume", "round", "queue", "deadline", "driver", "young", "major", "force")
GC = (
    "majors",
    "examined",
    "edges",
    "busy",
    "invalidated",
    "added",
    "reclaimed",
    "reclaimed_bytes",
    "gc_ns",
    "publish_ns",
    "scan_ns",
    "mark_ns",
    "sweep_ns",
)
TLS = ("minors", "majors", "traced", "finalized", "remarks", "reclaimed")
APPLICATION = ("checksum", "wall_ns", "drain_ns", "cpu_ns", "active_ns", "moves", "pace_calls")
PROFILES = ("sync", "one", "tokio", "share", "scale", "pressure", "isolation", "service")
M = 1 << 20


@dataclass(frozen=True)
class Job:
    suite: str
    case: str
    engine: str
    mode: str
    workers: int
    tasks: int
    count: int
    batch_size: int
    warm: int
    limit_kib: int = 4096


def jobs(suite):
    if suite == "one":
        for case in ("vm", "graph", "graph-hot"):
            for engine in ("gc", "tls", "inline", "bg", "sliced", *EXTERNAL):
                yield Job(
                    suite,
                    case,
                    engine,
                    "sync",
                    1,
                    1,
                    M if case == "vm" else M // 4,
                    512,
                    M // 8 if case == "vm" else M // 16,
                )
    elif suite == "sync":
        for case in (
            "vm",
            "vm-borrow",
            "graph",
            "graph-hot",
            "graph-cold",
            "graph-inline",
            "graph-hot-inline",
            "ast",
            "vm-once",
            "vm-borrow-once",
        ):
            engines = ["inline", "bg", "overlap", "sliced"]
            if "once" not in case:
                engines += ["gc", "tls"]
            for engine in engines:
                n = M if case.startswith("vm") else M // 4
                yield Job(suite, case, engine, "sync", 1, 1, n, 256, n // 8)
    elif suite in ("tokio", "share"):
        cases = (
            ("vm", "vm-borrow", "graph", "graph-hot", "graph-inline", "graph-hot-inline")
            if suite == "tokio"
            else ("vm-send", "hub", "hub-inline", "hub-frozen", "vm-once", "vm-borrow-once")
        )
        for case in cases:
            n = (
                4 * M
                if case in ("vm-borrow", "vm-borrow-once", "vm-send")
                else M
                if case.startswith("vm")
                else M // 2
            )
            local = ["inline", "bg", "budget", "paced-slice"]
            if "once" not in case and "frozen" not in case:
                local.extend(("gc", "tls"))
            for engine in local:
                yield Job(suite, case, engine, "local", 1, 16, n, 128, n // 8)
            for engine in ("inline", "bg", "budget", "overlap", "dual", "sliced", "paced-slice"):
                yield Job(suite, case, engine, "multi", 3, 16, n, 128, n // 8)
    elif suite == "scale":
        for case in ("vm-send", "graph-hot", "hub-frozen"):
            for workers in (1, 2, 3, 4):
                for engine in ("bg", "budget", "paced-slice"):
                    n = 4 * M if case == "vm-send" else M // 2
                    yield Job(suite, case, engine, "multi", workers, 16, n, 128, n // 8)
    elif suite == "service":
        for mode, workers in (("local", 1), ("multi", 3)):
            yield Job(suite, "timer", "clock", mode, workers, 2048, 2048, 1, 256)
        for case in ("vm", "vm-borrow", "hub", "hub-frozen"):
            batch = 512 if case.startswith("vm") else 192
            tasks = 2048
            n = tasks * batch
            local = ["inline", "paced-slice"]
            if case != "hub-frozen":
                local += ["gc", "tls"]
            for engine in local:
                yield Job(suite, case, engine, "local", 1, tasks, n, batch, n // 8)
            for engine in ("inline", "bg", "budget", "dual", "paced-slice"):
                yield Job(suite, case, engine, "multi", 3, tasks, n, batch, n // 8)
    elif suite == "isolation":
        for case in ("vm", "vm-borrow", "graph", "graph-hot", "graph-inline", "graph-hot-inline"):
            n = 24 * 128 * ({"vm": 256, "vm-borrow": 1024}.get(case, 128))
            for workers in (3, 4):
                yield Job(suite, case, "tls", "shards", workers, 24, n, 128, n // 8)
                for engine in ("bg", "budget", "dual", "paced-slice"):
                    yield Job(suite, case, engine, "multi", workers, 24, n, 128, n // 8)
    elif suite == "pressure":
        for case in ("vm", "graph-hot"):
            n = M if case == "vm" else M // 2
            for limit in (512, 2048, 4096, 8192):
                for engine in ("budget", "dual", "paced-slice"):
                    yield Job(suite, case, engine, "multi", 3, 16, n, 128, n // 8, limit)
            for engine in ("pace", "bg"):
                yield Job(suite, case, engine, "multi", 3, 16, n, 128, n // 8)
    else:
        raise ValueError(suite)


def cmd(job, cpus):
    args = ["taskset", "-c", cpus, BIN / "rss"]
    engine = job.engine
    if engine not in EXTERNAL:
        binary = {"tls": "local", "gc": "upstream"}.get(engine, "shared")
        return args + [
            BIN / binary,
            engine,
            job.mode,
            job.case,
            str(job.count),
            str(job.batch_size),
            str(job.tasks),
            str(job.workers),
            str(job.warm),
        ]
    if engine in ("g1", "zgc"):
        args += ["java", "-XX:ActiveProcessorCount=1", "-Xms32m", "-Xmx128m", "-Xbatch"]
        args += ["-XX:+UseG1GC"] if engine == "g1" else ["-XX:+UseZGC", "-XX:+ZGenerational"]
        args += ["-cp", BIN, "Bench"]
    elif engine == "go":
        args.append(BIN / "go")
    else:
        args += ["node", "--expose-gc", "--max-old-space-size=128", ROOT.parent / "benchmarks/bench.js"]
    return args + [job.case, str(job.count), str(job.batch_size), str(job.warm), "auto"]


def environment(job):
    env = dict(os.environ)
    for key in list(env):
        if key.startswith(("YGC_", "BENCH_")) or key in (
            "PROBES",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
            "JDK_JAVA_OPTIONS",
            "GOMEMLIMIT",
            "GODEBUG",
            "NODE_OPTIONS",
            "RUST_MIN_STACK",
        ):
            del env[key]
    if job.suite == "service":
        env["YGC_SERVICE"] = "1"
    if job.suite in ("isolation", "profile"):
        env["YGC_NO_PROBE"] = "1"
    env.update(GOMAXPROCS="1", GOGC="100", YGC_PACE=str(job.limit_kib * 1024))
    return env


def throttled():
    path = Path("/sys/fs/cgroup/cpu.stat")
    if path.exists():
        return int(dict(x.split() for x in path.read_text().splitlines()).get("throttled_usec", 0))
    return 0


def parse(job, raw):
    groups = {}
    allowed = {
        "RESULT",
        "XFER",
        "DEBT",
        "GC",
        "TLS",
        "WINDOW",
        "OLD",
        "SLICES",
        "POOL",
        "CYCLES",
        "RSS",
        "CPU_US",
        *(x.upper() for x in SERIES),
    }
    for line in raw.splitlines():
        parts = line.split()
        if parts and parts[0] in allowed:
            assert parts[0] not in groups, parts[0]
            groups[parts[0]] = list(map(int, parts[1:]))
    record = asdict(job)
    record.update(
        rss_kib=groups["RSS"][0],
        process_cpu_us=sum(groups["CPU_US"]),
        warm_rounds=3 if job.mode == "sync" else 1,
    )
    if job.engine in EXTERNAL:
        checksum, wall, drain, cycles, _ = groups["RESULT"]
        record.update(checksum=checksum, wall_ns=wall, drain_ns=drain, cycles=cycles)
    else:
        record.update(zip(APPLICATION, groups["RESULT"], strict=True))
        record["cycles"] = groups["CYCLES"][0]
        record.update(
            zip(
                ("exchanges", "cross_lane", "exchange_sum", "sent", "remote"),
                groups["XFER"],
                strict=True,
            )
        )
        if job.engine == "tls":
            record.update(zip(TLS, groups["TLS"], strict=True))
        elif job.engine != "gc":
            record.update(zip(GC, groups["GC"], strict=True))
            record.update(
                zip(("pending_bytes", "charged_bytes", "pool_at_end"), groups["DEBT"], strict=True)
            )
            record.update(zip(("pool_reserved", "pages", "pace_requests"), groups["POOL"], strict=True))
            record.update(
                zip(
                    ("history_size", "max_batch_bytes", "roots", "retained"),
                    groups["WINDOW"],
                    strict=True,
                )
            )
            record["old_only"] = groups["OLD"][0]
            record.update(zip(("slices", "max_slice_ns"), groups["SLICES"], strict=True))
    record["samples"] = {name: groups[name.upper()] for name in SERIES if groups.get(name.upper())}
    return record


def verify(row, check_oracle=True):
    name, total, tasks = row["case"], row["count"], row["tasks"]
    sync = row["mode"] == "sync"
    if check_oracle:
        want = expected(family(name), total, tasks, sync)
        assert row["checksum"] == want, (name, row["checksum"], want)
    if "reclaimed" in row:
        assert row["reclaimed"] == allocations(name, total, tasks, sync), (
            row["engine"],
            name,
            row["reclaimed"],
            allocations(name, total, tasks, sync),
        )
    measurements = row["samples"]
    batches = total // row["batch_size"]
    assert len(measurements["batch"]) == batches
    if "gc_ns" in row:
        assert len(measurements["force"]) == 1
        assert row["history_size"] == min(row["cycles"], 8192)
        assert row["old_only"] <= row["majors"] <= row["cycles"]
        if "slices" in row:
            if row.get("scheduled_as", row["engine"]) in ("sliced", "paced-slice"):
                assert row["slices"] >= 4 * row["old_only"]
            else:
                assert row["slices"] == row["max_slice_ns"] == 0
        assert row["gc_ns"] >= sum(row[x] for x in ("publish_ns", "scan_ns", "mark_ns", "sweep_ns"))
    if not sync:
        assert len(measurements["round"]) == len(measurements["resume"]) == batches
        assert all(
            x + y == z
            for x, y, z in zip(
                measurements["batch"], measurements["resume"], measurements["round"], strict=True
            )
        )
        service = row["suite"] == "service"
        ticks = (
            tasks
            if service
            else 0
            if row["suite"] in ("isolation", "profile")
            else row["active_ns"] // 200_000
        )
        for field in ("queue", "driver", "deadline"):
            assert len(measurements.get(field, [])) == ticks
        if service:
            assert batches == tasks
            assert all(
                x + y + z == d
                for x, y, z, d in zip(
                    *(measurements[k] for k in ("queue", "driver", "round", "deadline")), strict=True
                )
            )
        else:
            assert all(
                x + y == z
                for x, y, z in zip(
                    *(measurements.get(k, []) for k in ("queue", "driver", "deadline")), strict=True
                )
            )
        assert 0 <= row["moves"] <= batches
        assert row["sent"] == (batches if name == "vm-send" else 0)
        assert 0 <= row["remote"] <= row["sent"]
        if row["mode"] in ("local", "shards") or row["workers"] == 1:
            assert row["moves"] == row["remote"] == 0
        if family(name) == "hub":
            n = total // tasks
            assert row["exchanges"] == total and 0 <= row["cross_lane"] <= total
            assert (
                row["exchange_sum"] == total * (16384 + n - 1) + n * tasks * (tasks - 1) // 2 * 1_000_003
            )
    assert row["rss_kib"] > 0 and row["wall_ns"] > 0 and row["drain_ns"] >= 0


def run(job, cpus):
    command = cmd(job, cpus)
    start = throttled()
    p = subprocess.run(
        command, cwd=ROOT, env=environment(job), capture_output=True, text=True, timeout=180
    )
    throttle = throttled() - start
    if p.returncode:
        raise RuntimeError((command, p.returncode, p.stderr[-4000:]))
    row = parse(job, p.stdout)
    row.update(cpus=cpus, throttled_us=throttle)
    verify(row)
    return row


def main():
    p = argparse.ArgumentParser()
    p.add_argument("suite", choices=PROFILES)
    p.add_argument("--reps", type=int, default=11)
    p.add_argument("--seed", type=int, default=20261218)
    p.add_argument("--cpus")
    p.add_argument("--quick", action="store_true")
    p.add_argument("--cases", nargs="+")
    p.add_argument("--engines", nargs="+")
    p.add_argument("--out", type=Path)
    args = p.parse_args()
    assert __debug__, "verification requires Python assertions"
    cpus = args.cpus or ",".join(
        map(str, sorted(os.sched_getaffinity(0))[: 1 if args.suite == "one" else 4])
    )
    schedule = [
        j
        for j in jobs(args.suite)
        if (not args.cases or j.case in args.cases) and (not args.engines or j.engine in args.engines)
    ]
    if args.quick:
        schedule = [
            replace(j, tasks=128, count=128 * j.batch_size, warm=32 * j.batch_size)
            if j.suite == "service"
            else replace(j, count=24576, warm=6144)
            if j.suite == "isolation"
            else replace(j, count=32768, warm=8192)
            for j in schedule
        ]
    assert schedule and len(set(schedule)) == len(schedule)
    out = args.out or ROOT / "tmp" / f"{args.suite}.jsonl.gz"
    out.parent.mkdir(exist_ok=True, parents=True)
    print(f"{args.suite} | {len(schedule)} jobs x {args.reps} | CPUs {cpus}", flush=True)
    # Keep reference evaluation outside the timed processes.
    for j in schedule:
        expected(family(j.case), j.count, j.tasks, j.mode == "sync")
    seed = args.seed + PROFILES.index(args.suite)
    rng = random.Random(seed)
    start = time.monotonic()
    with gzip.open(out, "wt", compresslevel=2) as f:
        for sample in range(args.reps):
            rng.shuffle(schedule)
            for i, j in enumerate(schedule):
                row = run(j, cpus)
                row.update(rep=sample, index=i, seed=seed, quick=args.quick)
                f.write(json.dumps(row, separators=(",", ":")) + "\n")
            f.flush()
            print(f"block {sample + 1}/{args.reps} ok | {time.monotonic() - start:.1f}s", flush=True)


if __name__ == "__main__":
    main()
