#!/usr/bin/env python3
"""A second independent, shuffled pass on selected Tokio claims, without pooling builds."""

import argparse
import csv
import gzip
import hashlib
import json
import random
import time
from dataclasses import replace
from pathlib import Path

from analyze import aggregate, comparisons, grouped, read_gz, summarize, write_table
from measure import BIN, M, jobs, run, verify
from oracle import expected, family

CASES = {
    "tokio": ("vm", "vm-borrow", "graph", "graph-hot", "graph-hot-inline"),
    "share": ("vm-send", "hub", "hub-inline", "hub-frozen"),
    "fixed": ("vm", "vm-borrow", "vm-once", "vm-borrow-once"),
}
ENGINES = ("bg", "budget", "inline", "paced-slice", "dual")
METRICS = ("total_ms", "round_p99_us", "queue_p99_us", "rss_mib", "cpu_ms")
CURRENT = (*CASES, "service", "isolation")


def schedule(suite):
    if suite in ("service", "isolation"):
        return [j for j in jobs(suite) if suite == "isolation" or j.mode == "multi"]
    if suite == "fixed":
        # Use the exact same call count, warmup, seeds and batch sizes for
        # all four interpreter variants. Pair them in one randomized block.
        return [
            replace(j, suite=suite, count=M, warm=M // 8)
            for source in ("tokio", "share")
            for j in jobs(source)
            if j.case in CASES[suite]
            and (
                (j.mode == "multi" and j.engine in ("inline", "bg", "paced-slice"))
                or j.engine in ("gc", "tls")
            )
        ]
    return [
        j
        for j in jobs(suite)
        if j.case in CASES[suite] and ((j.mode == "multi" and j.engine in ENGINES) or j.engine == "tls")
    ]


def measure(args):
    manifest = (args.reference / "environment.txt").read_text()
    hashes = []
    for exe in ("shared", "local", "upstream", "rss"):
        digest = hashlib.sha256((BIN / exe).read_bytes()).hexdigest()
        line = digest + "  lab/target/bin/" + exe
        if not args.current:
            assert line in manifest, "Primary run must use identical binaries"
        hashes.append(line)
    args.folder.mkdir(parents=True, exist_ok=True)
    (args.folder / "environment.txt").write_text(
        f"CPU {args.cpus} seed {args.seed} runs {args.reps}\n" + "\n".join(hashes) + "\n"
    )
    for suite_index, suite in enumerate(args.suites):
        jobs_in_suite = schedule(suite)
        for j in jobs_in_suite:
            expected(family(j.case), j.count, j.tasks, False)
        seed = args.seed + suite_index
        rng = random.Random(seed)
        start = time.monotonic()
        with gzip.open(args.folder / f"{suite}.jsonl.gz", "wt", compresslevel=2) as f:
            for sample in range(args.reps):
                rng.shuffle(jobs_in_suite)
                for index, job in enumerate(jobs_in_suite):
                    row = run(job, args.cpus)
                    row.update(rep=sample, index=index, seed=seed, quick=False)
                    f.write(json.dumps(row, separators=(",", ":")) + "\n")
                f.flush()
                print(
                    suite,
                    f"block {sample + 1}/{args.reps} | {time.monotonic() - start:.1f}s",
                    flush=True,
                )


def outcome(row, metric):
    if float(row[metric + "_hi"]) < 1:
        return "lower"
    if float(row[metric + "_lo"]) > 1:
        return "higher"
    return "uncertain"


def compare(reference, secondary):
    def ident(r):
        return r["suite"], r["test"], r["reference"]

    with (reference / "paired.csv").open() as f:
        primary = {ident(r): r for r in csv.DictReader(f)}
    for row in secondary:
        if row["suite"] == "fixed":
            continue
        earlier = primary[ident(row)]
        for metric in METRICS + (("deadline_p99_us",) if row["suite"] == "service" else ()):
            if not row.get(metric + "_ratio") or not earlier.get(metric + "_ratio"):
                continue
            values = {}
            for k, data in [("primary", earlier), ("repeat", row)]:
                for part in ("ratio", "lo", "hi"):
                    values[f"{k}_{part}"] = float(data[metric + "_" + part])
                values[k + "_outcome"] = outcome(data, metric)
            yield dict(
                suite=row["suite"], test=row["test"], reference=row["reference"], field=metric, **values
            )


def analyze(args):
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "environment.txt").write_bytes((args.folder / "environment.txt").read_bytes())
    data = []
    for suite in args.suites:
        for row in read_gz(args.folder / f"{suite}.jsonl.gz"):
            verify(row)
            assert row["suite"] == suite
            data.append(summarize(row))
    groups = grouped(data)
    assert len(groups) == sum(len(schedule(s)) for s in args.suites)
    reps = set(range(len(next(iter(groups.values())))))
    assert all(set(rows) == reps for rows in groups.values())
    for suite in args.suites:
        for rep in reps:
            assert {r["index"] for r in data if r["rep"] == rep and r["suite"] == suite} == set(
                range(len(schedule(suite)))
            )
    assert len({r["checksum"] for r in data if r["suite"] == "fixed"}) == 1
    with gzip.open(args.out / "processes.jsonl.gz", "wt", compresslevel=7) as f:
        for row in data:
            f.write(json.dumps(row, separators=(",", ":")) + "\n")
    pairs = list(comparisons(groups))
    write_table(args.out / "summary.csv", aggregate(groups))
    write_table(args.out / "paired.csv", pairs)
    write_table(args.out / "comparison.csv", compare(args.reference, pairs))
    print(len(groups), "groups", len(data), "fresh processes")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("folder", type=Path)
    p.add_argument("--reference", type=Path, default=Path("results"))
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--reps", type=int, default=11)
    p.add_argument("--seed", type=int, default=42761)
    p.add_argument("--cpus")
    p.add_argument("--analyze", action="store_true")
    p.add_argument(
        "--current",
        action="store_true",
        help="assess a new build separately and add 21 service and 60 isolation controls",
    )
    args = p.parse_args()
    args.suites = CURRENT if args.current else tuple(CASES)
    assert __debug__ and args.reps > 0
    if not args.analyze:
        assert args.cpus
        measure(args)
    analyze(args)


if __name__ == "__main__":
    main()
