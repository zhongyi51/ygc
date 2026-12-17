#!/usr/bin/env python3
"""Long-running windowed checks on exactly the lab workloads. Linux only."""

import argparse
import csv
import io
import statistics
import subprocess
from pathlib import Path

from analyze import write_table
from measure import ROOT, Job, M, environment
from oracle import allocations, expected, family

COUNTS = {"vm": M // 4, "vm-borrow": M, "graph-hot": M // 8, "hub-frozen": M // 8}
TASKS = 16


def measure(case, engine, windows, cpus, out, analyze=False):
    count = COUNTS[case]
    job = Job("profile", case, engine, "multi", 3, TASKS, count, 128, 0)
    oracle = expected(family(case), count, TASKS, False)
    table = 16386 if case.startswith("hub") else 0
    per_window = allocations(case, count, TASKS, False) - table + TASKS
    binary = ROOT / "lab/target/release/examples/steady"
    filename = out / f"{engine}-{case}.csv"
    if analyze:
        data = filename.read_text()
    else:
        data = subprocess.check_output(
            ["taskset", "-c", cpus, binary, engine, case, str(windows), str(count)],
            cwd=ROOT,
            env=environment(job),
            text=True,
            timeout=max(240, 5 * windows),
        )
    stats = [{key: int(v) for key, v in r.items()} for r in csv.DictReader(io.StringIO(data))]
    last = stats.pop()
    assert len(stats) == windows
    assert all(
        row["window"] == i
        and not row["drained"]
        and row["checksum"] == oracle
        and row["allocated"] <= table + per_window * i
        and row["allocated"] == row["reclaimed"] + row["live"]
        for i, row in enumerate(stats, 1)
    )
    assert last["window"] == windows and last["drained"] and last["checksum"] == oracle
    assert last["allocated"] == last["reclaimed"] == table + per_window * windows
    assert last["token_drops"] == TASKS * windows
    assert last["live"] == last["pending_bytes"] == 0
    if not analyze:
        filename.write_text(data)

    def rss(part):
        return statistics.median(r["rss_kib"] for r in part) / 1024

    q = windows // 4
    return dict(
        engine=engine,
        case=case,
        cpus=cpus,
        windows=windows,
        ops_per_window=count,
        checksum=oracle,
        elapsed_s=last["elapsed_us"] / 1e6,
        records=last["allocated"],
        reclaimed=last["reclaimed"],
        token_drops=last["token_drops"],
        cycles=last["cycles"],
        majors=last["major"],
        old_only=last["old_only"],
        slices=last["slices"],
        paced=last["paced"],
        first_q_rss_mib=rss(stats[:q]),
        second_q_rss_mib=rss(stats[q : 2 * q]),
        third_q_rss_mib=rss(stats[2 * q : 3 * q]),
        last_q_rss_mib=rss(stats[3 * q :]),
        # Linux VmHWM can undershoot a previous VmRSS read slightly.
        # Keep the independent observations and report the largest seen.
        last_hwm_mib=last["peak_kib"] / 1024,
        peak_rss_mib=max(max(r["rss_kib"], r["peak_kib"]) for r in [*stats, last]) / 1024,
        drained_rss_mib=last["rss_kib"] / 1024,
        drained_pool_mib=last["pool_bytes"] / M,
        sampled_peak_pending_mib=max(r["pending_bytes"] for r in stats) / M,
        sampled_peak_live_mib=max(r["live_bytes"] for r in stats) / M,
        remaining=last["live"],
    )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("out", type=Path)
    p.add_argument("--windows", type=int, default=128)
    p.add_argument("--cpus", required=True)
    p.add_argument(
        "--analyze", action="store_true", help="recheck the per-window CSVs without executing the binary"
    )
    p.add_argument("--cases", nargs="+", choices=COUNTS, default=list(COUNTS))
    p.add_argument(
        "--engines", nargs="+", choices=("budget", "dual", "paced-slice"), default=["paced-slice"]
    )
    args = p.parse_args()
    assert __debug__ and args.windows >= 4 and args.windows % 4 == 0
    args.out.mkdir(parents=True, exist_ok=True)
    if not args.analyze:
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--release",
                "--example",
                "steady",
                "--no-default-features",
                "--features",
                "shared",
            ],
            cwd=ROOT / "lab",
            check=True,
        )
    rows = []
    for case in args.cases:
        for engine in args.engines:
            row = measure(case, engine, args.windows, args.cpus, args.out, args.analyze)
            print(case, engine, row["records"], row["cycles"], "ok", flush=True)
            rows.append(row)
    write_table(args.out / "summary.csv", rows)


if __name__ == "__main__":
    main()
