#!/usr/bin/env python3
"""Use the study's unchanged workloads and integer oracle for both ygc features.

Linux + taskset + C compiler + Python >= 3.10. Run without other builds or
benchmarks on the same machine. See docs/features.zh-CN.md for methodology.
"""
import argparse
import csv
from dataclasses import replace
import gzip
import hashlib
import io
import json
import math
import os
from pathlib import Path
import random
import shutil
from statistics import median
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
LAB = ROOT / "shared/lab"
TARGET = ROOT / "target/feature-bench"
sys.path.insert(0, str(ROOT / "shared/tools"))
import measure  # noqa: E402

BINS = {
    "upstream": "upstream",
    "compat": "local",
    "local": "local,facade",
    "shared": "shared,facade",
}
CASES = ("vm", "vm-borrow", "graph", "graph-hot")
OPS = ("borrowed", "deref", "clone_drop", "cell_read", "cell_write", "set_edge")
SEED = 0xB0A0
KEYS = ("suite", "mode", "case", "backend")
VALUES = ("total_ms", "cpu_ms", "batch_p99_us", "round_p99_us", "max_rss_mib", "drain_ms")


def build():
    TARGET.mkdir(parents=True, exist_ok=True)
    subprocess.run(["cc", "-O2", ROOT / "benchmarks/tools/rss.c", "-o", TARGET / "rss"], check=True)
    for name, features in BINS.items():
        subprocess.run(
            ["cargo", "build", "--locked", "--release", "--no-default-features",
             "--features", features, "--bin", "ygc-lab"],
            cwd=LAB, env=dict(os.environ, CARGO_TARGET_DIR=str(LAB / "target")), check=True,
        )
        shutil.copyfile(LAB / "target/release/ygc-lab", TARGET / name)
        (TARGET / name).chmod(0o755)
    for mode in ("local", "shared"):
        command = ["cargo", "build", "--locked", "--release", "--bench", "operations",
                   "--message-format=json-render-diagnostics"]
        if mode == "shared":
            command.extend(["--features", "concurrent"])
        output = subprocess.check_output(command, cwd=ROOT, text=True)
        binary, = [
            entry["executable"] for entry in map(json.loads, output.splitlines())
            if entry.get("executable") and entry["target"]["name"] == "operations"
        ]
        shutil.copy2(binary, TARGET / ("operations-" + mode))


def operations(out, pinned, reps):
    rng = random.Random(SEED)
    rows = []
    for rep in range(1, reps + 1):
        modes = ["local", "shared"]
        rng.shuffle(modes)
        for mode in modes:
            argv = ["taskset", "-c", pinned, TARGET / ("operations-" + mode)]
            raw = subprocess.check_output(argv, text=True)
            lines = [s.split() for s in raw.splitlines()]
            assert tuple(x[0] for x in lines) == OPS
            for label, n, ns in lines:
                rows.append(dict(op=label, backend=mode, rep=rep, cpu=pinned,
                                 n=int(n), ns=int(ns), ns_per_op=int(ns) / int(n)))
    table(out / "operations.csv", rows)


def jobs(cpus, quick):
    # Restrict the one-CPU control to the exact same synchronous input.
    for suite in ("sync", "one", "tokio", "isolation"):
        for j in measure.jobs("sync" if suite == "one" else suite):
            if j.case not in CASES:
                continue
            if suite == "sync":
                keep = j.engine in ("gc", "tls", "inline", "bg", "sliced")
            elif suite == "one":
                keep = j.case in ("vm", "graph-hot") and j.engine in ("tls", "inline", "bg")
            elif suite == "tokio":
                keep = j.case != "graph" and (
                    j.engine in ("tls", "inline", "bg", "budget")
                    if j.mode == "local" else j.engine in ("bg", "budget", "paced-slice")
                )
            else:
                keep = j.case != "graph" and j.workers == 3 and j.engine in ("tls", "bg", "budget")
            if not keep:
                continue
            if quick:
                n = j.batch_size * j.tasks * 16
                j = replace(j, count=n, warm=n // 8)
            j = replace(j, suite=suite)
            pinned = cpus.split(",")[0] if suite == "one" else cpus
            yield j, pinned, j.engine
            if suite == "sync" and j.engine == "tls":
                yield j, pinned, "compat"


def run(job, cpus, backend):
    argv = measure.cmd(job, cpus)
    if backend == "compat":
        argv[4] = TARGET / "compat"
    before = measure.throttled()
    proc = subprocess.run(
        argv, cwd=ROOT, env=measure.environment(job), text=True,
        capture_output=True, timeout=180, check=False,
    )
    throttled = measure.throttled() - before
    if proc.returncode:
        raise RuntimeError((argv, proc.returncode, proc.stderr[-4000:]))
    row = measure.parse(job, proc.stdout)
    row.update(backend=backend, cpus=cpus, throttled_us=throttled)
    measure.verify(row)
    return row


def p99(samples):
    return sorted(samples)[math.ceil(len(samples) * .99) - 1] / 1000


def flatten(row):
    samples = row["samples"]
    return {
        **{k: row[k] for k in KEYS},
        "rep": row["rep"], "order": row["order"], "cpus": row["cpus"],
        "operations": row["count"], "batch_size": row["batch_size"], "tasks": row["tasks"],
        "checksum": row["checksum"], "reclaimed": row.get("reclaimed", ""),
        "total_ms": (row["wall_ns"] + row["drain_ns"]) / 1e6,
        "cpu_ms": row["cpu_ns"] / 1e6,
        "batch_p99_us": p99(samples["batch"]),
        "round_p99_us": p99(samples["round"]) if "round" in samples else "",
        "max_rss_mib": row["rss_kib"] / 1024,
        "drain_ms": row["drain_ns"] / 1e6,
        "throttled_us": row["throttled_us"],
    }


def table(path, rows, *, check=False):
    f = io.StringIO(newline="")
    writer = csv.DictWriter(f, fieldnames=list(rows[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
    if check:
        assert path.read_text() == f.getvalue(), f"summary mismatch: {path}"
    else:
        path.write_text(f.getvalue())


def stored_rows(path):
    with path.open() as f:
        for row in csv.DictReader(f):
            for k, value in row.items():
                if value != "" and k not in (*KEYS, "cpus"):
                    row[k] = float(value) if k in VALUES else int(value)
            yield row


def summarize(out, *, check=False, tables_only=False):
    meta = json.loads((out / "environment.json").read_text())
    if tables_only:
        rows = list(stored_rows(out / "processes.csv"))
    else:
        rows = []
        with gzip.open(out / "raw.jsonl.gz", "rt") as f:
            for line in f:
                raw = json.loads(line)
                measure.verify(raw)
                rows.append(flatten(raw))
        table(out / "processes.csv", rows, check=check)

    plan = {(j.suite, j.mode, j.case, backend): (j, cpus)
            for j, cpus, backend in jobs(meta["cpus"], meta["quick"])}
    groups = {}
    for row in rows:
        key = tuple(row[k] for k in KEYS)
        job, cpus = plan[key]
        assert row["cpus"] == cpus
        assert (row["tasks"], row["operations"], row["batch_size"]) == (
            job.tasks, job.count, job.batch_size)
        sync = job.mode == "sync"
        assert row["checksum"] == measure.expected(measure.family(job.case), job.count, job.tasks, sync)
        if job.engine != "gc":
            assert row["reclaimed"] == measure.allocations(job.case, job.count, job.tasks, sync)
        assert 0 <= row["drain_ms"] < row["total_ms"]
        assert row["cpu_ms"] > 0 and row["batch_p99_us"] > 0 and row["max_rss_mib"] > 0
        if sync:
            assert row["round_p99_us"] == ""
        else:
            assert row["round_p99_us"] >= row["batch_p99_us"]
        groups.setdefault(key, []).append(row)
    assert len(rows) == meta["reps"] * meta["jobs"] and len(groups) == meta["jobs"] == len(plan)
    for rep in range(1, meta["reps"] + 1):
        assert sorted(r["order"] for r in rows if r["rep"] == rep) == list(range(1, len(plan) + 1))
    summary = []
    for key, runs in sorted(groups.items()):
        assert sorted(r["rep"] for r in runs) == list(range(1, meta["reps"] + 1))
        assert len({r["checksum"] for r in runs}) == 1
        stats = {k: round(median(r[k] for r in runs), 4) if runs[0][k] != "" else "" for k in VALUES}
        summary.append({
            **dict(zip(KEYS, key)), "n": len(runs),
            "ops": runs[0]["operations"], "batch": runs[0]["batch_size"],
            **stats, "throttled_runs": sum(r["throttled_us"] > 0 for r in runs),
        })
    table(out / "medians.csv", summary, check=check)
    with (out / "operations.csv").open() as f:
        operations_data = list(csv.DictReader(f))
    assert len(operations_data) == meta["reps"] * len(OPS) * 2
    for label in OPS:
        for mode in ("local", "shared"):
            series = [x for x in operations_data if x["op"] == label and x["backend"] == mode]
            assert {int(x["rep"]) for x in series} == set(range(1, meta["reps"] + 1))
            assert all(0 < float(x["ns_per_op"]) == int(x["ns"]) / int(x["n"]) for x in series)
    level = "process summaries" if tables_only else "raw process records"
    print(f"Checked {len(rows)} {level} in {len(summary)} configurations.")


def main():
    if not __debug__:
        raise RuntimeError("Use Python assertions for the independent oracle")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("build", "run", "verify", "verify-tables"))
    parser.add_argument("--reps", type=int, default=11)
    parser.add_argument("--quick", action="store_true")
    parser.add_argument("--out", type=Path, default=TARGET / "results")
    parser.add_argument("--cpus", help="Comma-separated CPU IDs, default: first four allowed")
    args = parser.parse_args()
    if args.action == "build":
        return build()
    out = args.out
    if args.action in ("verify", "verify-tables"):
        return summarize(out, check=True, tables_only=args.action == "verify-tables")
    assert args.reps > 0
    cpus = args.cpus or ",".join(map(str, sorted(os.sched_getaffinity(0))[:4]))
    measure.BIN = TARGET
    series = list(jobs(cpus, args.quick))
    print(f"{len(series)} configurations, {args.reps} repetitions on CPUs {cpus}", flush=True)
    out.mkdir(parents=True, exist_ok=True)
    metadata = {
        "cpus": cpus, "seed": SEED, "quick": args.quick, "jobs": len(series), "reps": args.reps,
        "rustc": subprocess.check_output(["rustc", "-Vv"], text=True).strip(),
        "machine": os.uname().machine,
        "cpu": next((line.split(":")[-1].strip()
                     for line in Path("/proc/cpuinfo").read_text().splitlines()
                     if "model name" in line or line.startswith("Processor")), os.uname().machine),
        "quota": Path("/sys/fs/cgroup/cpu.max").read_text().strip()
                 if Path("/sys/fs/cgroup/cpu.max").exists() else None,
        "binaries": {
            name: hashlib.sha256((TARGET / name).read_bytes()).hexdigest()
            for name in (*BINS, "operations-local", "operations-shared")
        },
    }
    (out / "environment.json").write_text(json.dumps(metadata, indent=2) + "\n")
    operations(out, cpus.split(",")[0], args.reps)
    rng = random.Random(SEED)
    with gzip.open(out / "raw.jsonl.gz", "wt", compresslevel=4) as f:
        for rep in range(1, args.reps + 1):
            rng.shuffle(series)
            for i, (job, pinned, backend) in enumerate(series):
                row = run(job, pinned, backend)
                row.update(rep=rep, order=i + 1)
                f.write(json.dumps(row, separators=(",", ":")) + "\n")
            f.flush()
            print(f"Finished {rep}/{args.reps}", flush=True)
    summarize(out)


if __name__ == "__main__":
    main()
