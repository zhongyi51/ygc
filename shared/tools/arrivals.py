#!/usr/bin/env python3
"""Supplementary open-loop Tokio arrival-rate sweep. Keep it out of the primary matrix."""

import argparse
import gzip
import json
import random
import subprocess
import time
from dataclasses import replace
from pathlib import Path

from analyze import aggregate, comparisons, grouped, read_gz, summarize, write_table
from measure import BIN, ROOT, cmd, environment, jobs, parse, throttled, verify
from oracle import expected, family

RATES = (3125, 6250, 12500, 25000)
BURST = 16
# An unlimited wake group exercises the old broadcast behavior in the same binary.
BROADCAST = (1 << 64) - 1
FLOW_RATES = (6250, 12500, 25000)
# label -> schedule, wake limit, in-flight tasks (zero means no admission gate)
FLOW = {
    "bg": ("bg", 16, 0),
    "broadcast": ("paced-slice", BROADCAST, 0),
    "paced-slice": ("paced-slice", 16, 0),
    "gate-64": ("paced-slice", 16, 64),
    "broadcast-64": ("paced-slice", BROADCAST, 64),
    "bg-64": ("bg", 16, 64),
    "wake-4": ("paced-slice", 4, 0),
    "wake-64": ("paced-slice", 64, 0),
}

ENGINES = ("inline", "bg", "budget", "dual", "paced-slice", "clock")
KEYS = """case engine reps offer_rps deadline_p50_us deadline_p95_us deadline_p99_us
deadline_p999_us deadline_gt10ms_pct driver_p99_us queue_p99_us batch_p99_us resume_p99_us
round_p99_us pace_requests total_ms drain_ms cpu_ms rss_mib pending_mib migration_pct
throttled_runs deadline_n checksum""".split()


def schedule(flow=False):
    if flow:
        return [
            replace(j, engine=label)
            for j in jobs("service")
            if j.mode == "multi" and j.engine == "paced-slice"
            for label in FLOW
            if not label.startswith("wake-") or j.case == "vm"
        ]
    return [job for job in jobs("service") if job.mode == "multi" and job.engine in ENGINES]


def run_one(job, cpus, rate, flow=False):
    period = BURST * 1_000_000 // rate
    assert period * rate == BURST * 1_000_000
    schedule_name, cap, gate = FLOW[job.engine] if flow else (job.engine, BROADCAST, 0)
    command = cmd(replace(job, engine=schedule_name), cpus)
    command[4] = BIN / ("flow" if flow else "arrivals")
    before = throttled()
    p = subprocess.run(
        command,
        cwd=ROOT,
        env=dict(
            environment(job), YGC_BURST_US=str(period), YGC_INFLIGHT=str(gate), YGC_WAKE_GROUP=str(cap)
        ),
        check=True,
        text=True,
        capture_output=True,
        timeout=45,
    )
    throttle = throttled() - before
    assert f"PERIOD {BURST} {period}" in p.stdout.splitlines()
    assert f"LIMITS {gate} {cap}" in p.stdout.splitlines()
    row = parse(job, p.stdout)
    if flow:
        row.update(scheduled_as=schedule_name, wake_max=cap, in_flight=gate)
    row.update(offer_rps=rate, cpus=cpus, throttled_us=throttle)
    verify(row)
    return row


def run(folder, cpus, seed, reps, flow=False):
    name = "flow" if flow else "arrivals"
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--no-default-features",
            "--features",
            "shared,arrivals",
        ],
        cwd=ROOT / "lab",
        check=True,
    )
    subprocess.run(["cp", BIN.parent / "release/ygc-lab", BIN / name], check=True)
    tasks = [(job, rate) for job in schedule(flow) for rate in (FLOW_RATES if flow else RATES)]
    for job, _ in tasks:
        expected(family(job.case), job.count, job.tasks, False)
    rng = random.Random(seed)
    start = time.monotonic()
    with gzip.open(folder / f"{name}.jsonl.gz", "wt", compresslevel=2) as out:
        for block in range(reps):
            rng.shuffle(tasks)
            for i, (job, rate) in enumerate(tasks):
                row = run_one(job, cpus, rate, flow)
                row.update(seed=seed, rep=block, index=i, quick=False)
                out.write(json.dumps(row, separators=(",", ":")) + "\n")
            out.flush()
            print(f"block {block + 1}/{reps} | {time.monotonic() - start:.1f}s", flush=True)


def analyze(folder, dest, flow=False):
    name = "flow" if flow else "arrivals"
    rates = FLOW_RATES if flow else RATES
    jobs_set = schedule(flow)
    dest.mkdir(parents=True, exist_ok=True)
    reduced = []
    for row in read_gz(folder / f"{name}.jsonl.gz"):
        verify(row)
        assert row["offer_rps"] in rates and row["suite"] == "service"
        if flow:
            assert (row["scheduled_as"], row["wake_max"], row["in_flight"]) == FLOW[row["engine"]]
        reduced.append(summarize(row))
    reps = len(set(r["rep"] for r in reduced))
    assert len(reduced) == len(rates) * len(jobs_set) * reps > 0
    for i in range(reps):
        assert {r["index"] for r in reduced if r["rep"] == i} == set(range(len(rates) * len(jobs_set)))
    results = []
    pairs = []
    with gzip.open(dest / "processes.jsonl.gz", "wt", compresslevel=7) as out:
        for r in reduced:
            out.write(json.dumps(r, separators=(",", ":")) + "\n")
    for rate in rates:
        groups = grouped(r for r in reduced if r["offer_rps"] == rate)
        assert len(groups) == len(jobs_set)
        assert all(set(rows) == set(range(reps)) for rows in groups.values())
        for r in aggregate(groups):
            results.append({k: r.get(k) for k in KEYS})
        for pair in comparisons(groups):
            pairs.append(dict(offer_rps=rate, **pair))
    write_table(dest / "summary.csv", results)
    write_table(dest / "paired.csv", pairs)
    print(len(results), "groups", len(reduced), "processes")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("folder", type=Path)
    p.add_argument("--results", type=Path)
    p.add_argument("--reps", type=int, default=11)
    p.add_argument("--seed", type=int)
    p.add_argument(
        "--flow", action="store_true", help="paired comparison of progress wakes and ingress gates"
    )
    p.add_argument("--cpus")
    p.add_argument("--analyze", action="store_true")
    args = p.parse_args()
    assert __debug__ and args.reps > 0
    if not args.analyze:
        assert args.cpus
        args.folder.mkdir(parents=True, exist_ok=True)
        seed = args.seed if args.seed is not None else 13909 if args.flow else 18965
        run(args.folder, args.cpus, seed, args.reps, args.flow)
    analyze(args.folder, args.results or args.folder, args.flow)


if __name__ == "__main__":
    main()
