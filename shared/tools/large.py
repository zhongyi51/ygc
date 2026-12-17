#!/usr/bin/env python3
"""Hot four-edge graphs with up to a million pre-tenured, permanently rooted anchors."""

import argparse
import gzip
import json
import random
import subprocess
import time
from dataclasses import asdict
from functools import lru_cache
from pathlib import Path

from analyze import aggregate, comparisons, grouped, read_gz, summarize, write_table
from measure import BIN, ROOT, Job, M, environment, throttled
from oracle import graph, rot

TASKS = 16
BATCH = 128
DEFAULT_SLICE = 8192
FIELDS = """checksum setup_ns wall_ns drain_ns cpu_ns reclaimed pending_bytes
live_bytes cycles auto_majors slices pace_requests examined edges max_slice_ns max_old_ns""".split()


def schedule(quick, layouts=False):
    for anchors in (16384, 32768) if quick else (M // 4, M):
        if layouts:
            for name in ("dual", "paced-slice", "indexed-dual", "indexed-paced-slice", "native"):
                yield anchors, name, DEFAULT_SLICE, M // 16 if quick else M
            continue
        for engine, size in [
            ("inline", DEFAULT_SLICE),
            ("bg", DEFAULT_SLICE),
            ("budget", DEFAULT_SLICE),
            ("dual", DEFAULT_SLICE),
            ("paced-slice", 2048),
            ("paced-slice", DEFAULT_SLICE),
            ("paced-slice", 32768),
        ]:
            yield anchors, engine, size, M // 16 if quick else M


@lru_cache(None)
def oracle(anchors, steps):
    total = 0
    for i in range(TASKS):
        seed = 0x12345678 ^ (i * 0x9E3779B9 & 0xFFFFFFFF)
        value = graph(steps // TASKS, seed, 0x243F6A88 ^ i, anchors // TASKS, 1)
        total = rot(total, 5) ^ value
    return total


def allocations(row):
    if row["engine"] == "native":
        return 0
    fixed = 0 if row["engine"].startswith("indexed-") else row["anchors"]
    return fixed + row["count"] * 2


def verify(row):
    assert row["checksum"] == oracle(row["anchors"], row["count"])
    assert row["reclaimed"] == allocations(row)
    assert row["cycles"] >= row["auto_majors"] + 1
    assert row["rss_kib"] > 0
    assert row["wall_ns"] > 0 and row["drain_ns"] > 0
    batch, rounds = row["samples"]["batch"], row["samples"]["round"]
    assert len(batch) == len(rounds) == row["count"] // BATCH
    assert all(0 <= x <= y for x, y in zip(batch, rounds, strict=True))
    if "paced-slice" not in row["engine"]:
        assert row["slices"] == row["max_slice_ns"] == 0
    if row["engine"] == "native":
        assert row["examined"] == row["edges"] == row["pace_requests"] == 0


def trial(cpus, anchors, engine, size, steps, suite):
    name = engine if size == DEFAULT_SLICE else f"{engine}-{size}"
    job = Job(suite, f"hot-{anchors}", name, "multi", 3, TASKS, steps, BATCH, 0)
    command = [
        "taskset",
        "-c",
        cpus,
        BIN / "rss",
        BIN.parent / "release/examples/large",
        engine.removeprefix("indexed-"),
        str(anchors),
        str(steps),
        str(size),
    ]
    if suite == "layout":
        command.append(
            "indexed" if engine.startswith("indexed-") else "owned" if engine == "native" else "managed"
        )
    before = throttled()
    p = subprocess.run(
        command, cwd=ROOT, env=environment(job), text=True, capture_output=True, timeout=90
    )
    if p.returncode:
        raise RuntimeError((command, p.stderr[-2000:]))
    values = {
        line.split()[0]: list(map(int, line.split()[1:])) for line in p.stdout.splitlines() if line
    }
    row = asdict(job)
    row.update(dict(zip(FIELDS, values["LARGE"], strict=True)))
    row.update(
        anchors=anchors,
        slice_rows=size,
        cpus=cpus,
        throttled_us=throttled() - before,
        rss_kib=values["RSS"][0],
        samples={"batch": values["BATCH"], "round": values["ROUND"]},
    )
    verify(row)
    return row


def run(args):
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--no-default-features",
            "--features",
            "shared",
            "--example",
            "large",
        ],
        cwd=ROOT / "lab",
        check=True,
    )
    tasks = list(schedule(args.quick, args.layouts))
    for anchors, _, _, steps in tasks:
        oracle(anchors, steps)
    rng = random.Random(args.seed)
    start = time.monotonic()
    with gzip.open(args.folder / f"{args.suite}.jsonl.gz", "wt", compresslevel=2) as out:
        for rep in range(args.reps):
            rng.shuffle(tasks)
            for index, task in enumerate(tasks):
                r = trial(args.cpus, *task, args.suite)
                r.update(index=index, rep=rep, seed=args.seed, quick=args.quick)
                out.write(json.dumps(r, separators=(",", ":")) + "\n")
            out.flush()
            print(f"block {rep + 1}/{args.reps} | {time.monotonic() - start:.1f}s", flush=True)


def analyze(folder, dest, suite="large"):
    dest.mkdir(parents=True, exist_ok=True)
    records = []
    for row in read_gz(folder / f"{suite}.jsonl.gz"):
        assert row["suite"] == suite
        verify(row)
        # Keep these measurements separate from a cycle's own GC phases.
        item = dict(row)
        debt = item.pop("pending_bytes")
        item = summarize(item)
        item.update(
            setup_ms=row["setup_ns"] / 1e6,
            with_setup_ms=(row["setup_ns"] + row["wall_ns"] + row["drain_ns"]) / 1e6,
            pending_mib=debt / M,
            end_live_mib=row["live_bytes"] / M,
            max_slice_ms=row["max_slice_ns"] / 1e6,
            max_old_ms=row["max_old_ns"] / 1e6,
            round_gt10ms_pct=100
            * sum(v > 10_000_000 for v in row["samples"]["round"])
            / len(row["samples"]["round"]),
        )
        records.append(item)
    groups = grouped(records)
    assert {
        (
            r["anchors"],
            r["engine"].removesuffix("-2048").removesuffix("-32768"),
            r["slice_rows"],
            r["count"],
        )
        for r in records
    } == set(schedule(records[0]["quick"], suite == "layout"))
    assert len(groups) == len(list(schedule(records[0]["quick"], suite == "layout")))
    reps = set(range(len(next(iter(groups.values())))))
    assert all(set(rows) == reps for rows in groups.values())
    for rep in reps:
        assert {r["index"] for r in records if r["rep"] == rep} == set(range(len(groups)))
    with gzip.open(dest / "processes.jsonl.gz", "wt", compresslevel=7) as out:
        for item in records:
            out.write(json.dumps(item, separators=(",", ":")) + "\n")
    write_table(dest / "summary.csv", aggregate(groups))
    write_table(dest / "paired.csv", comparisons(groups))
    print(len(groups), "groups", len(records), "processes")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("folder", type=Path)
    p.add_argument("--results", type=Path)
    p.add_argument("--cpus")
    p.add_argument("--reps", type=int, default=11)
    p.add_argument("--seed", type=int, default=64738)
    p.add_argument("--quick", action="store_true")
    p.add_argument(
        "--layouts", action="store_true", help="compare per-task owned tables and managed graphs"
    )
    p.add_argument("--analyze", action="store_true")
    args = p.parse_args()
    args.suite = "layout" if args.layouts else "large"
    assert __debug__ and args.reps > 0
    if not args.analyze:
        assert args.cpus
        args.folder.mkdir(parents=True, exist_ok=True)
        run(args)
    analyze(args.folder, args.results or args.folder, args.suite)


if __name__ == "__main__":
    main()
