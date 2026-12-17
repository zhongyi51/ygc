#!/usr/bin/env python3
"""GNU/Linux-only allocator diagnostic in a separate build, after the measured work."""

import argparse
import random
import statistics
import subprocess
from pathlib import Path

import steady
from analyze import write_table
from measure import ROOT, Job, M, environment

CASE = "graph-hot"
ENGINES = ("budget", "dual", "paced-slice")
FIELDS = ("rss_kib", "anonymous_kib", "arena", "in_use", "free", "mmap")


def observe(args, rep, engine, index):
    directory = args.folder / str(rep)
    path = directory / f"{engine}-{CASE}"
    if not args.analyze:
        directory.mkdir(parents=True, exist_ok=True)
        binary = ROOT / "lab/target/release/examples/steady"
        count = steady.COUNTS[CASE]
        job = Job("profile", CASE, engine, "multi", 3, steady.TASKS, count, 128, 0)
        proc = subprocess.run(
            ["taskset", "-c", args.cpus, binary, engine, CASE, str(args.windows), str(count)],
            capture_output=True,
            cwd=ROOT,
            text=True,
            check=True,
            env=environment(job),
            timeout=max(240, 5 * args.windows),
        )
        path.with_suffix(".csv").write_text(proc.stdout)
        path.with_suffix(".log").write_text(proc.stderr)
    status = steady.measure(CASE, engine, args.windows, args.cpus, directory, analyze=True)
    raw = [line.split() for line in path.with_suffix(".log").read_text().splitlines()]
    assert [x[0] for x in raw] == ["BEFORE", "AFTER", "TRIM"]
    result = dict(case=CASE, engine=engine, windows=args.windows, rep=rep, index=index, seed=args.seed)
    for phase, *fields in raw[:2]:
        for key, value in zip(FIELDS, fields, strict=True):
            result[phase.lower() + "_" + key.removesuffix("_kib") + "_mib"] = int(value) / (
                1024 if key.endswith("_kib") else M
            )
    result.update(
        released_mib=result["before_rss_mib"] - result["after_rss_mib"],
        trim_success=int(raw[-1][1]),
        trim_ms=int(raw[-1][2]) / 1e6,
        checksum=status["checksum"],
        records=status["records"],
        remaining=status["remaining"],
        gc_pool_mib=status["drained_pool_mib"],
    )
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("folder", type=Path)
    parser.add_argument("--cpus", required=True)
    parser.add_argument("--results", type=Path)
    parser.add_argument("--windows", type=int, default=128)
    parser.add_argument("--reps", type=int, default=5)
    parser.add_argument("--seed", type=int, default=49334)
    parser.add_argument("--analyze", action="store_true")
    args = parser.parse_args()
    assert __debug__ and args.windows >= 4 and args.windows % 4 == 0 and args.reps > 0
    if not args.analyze:
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--release",
                "--no-default-features",
                "--features",
                "shared,trim",
                "--example",
                "steady",
            ],
            cwd=ROOT / "lab",
            check=True,
        )
    dest = args.results or args.folder
    dest.mkdir(parents=True, exist_ok=True)
    data = []
    order = list(ENGINES)
    rng = random.Random(args.seed)
    for rep in range(args.reps):
        rng.shuffle(order)
        for index, engine in enumerate(order):
            result = observe(args, rep, engine, index)
            print(rep, engine, result["records"], result["released_mib"], "MiB", flush=True)
            data.append(result)
    write_table(dest / "observations.csv", data)
    summary = []
    for engine in ENGINES:
        selected = [r for r in data if r["engine"] == engine]
        row = dict(case=CASE, engine=engine, reps=len(selected), windows=args.windows)
        for key in selected[0]:
            if key.endswith(("_mib", "_ms")):
                row[key] = statistics.median(x[key] for x in selected)
        row["trim_successes"] = sum(x["trim_success"] for x in selected)
        summary.append(row)
    write_table(dest / "summary.csv", summary)


if __name__ == "__main__":
    main()
