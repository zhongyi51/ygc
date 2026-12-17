#!/usr/bin/env python3
"""Isolate point writes to one managed adjacency list, with and without batching."""
import argparse
import gzip
import json
import os
from pathlib import Path
import random
import shutil
from statistics import median
import subprocess
from functools import lru_cache

from analyze import write_csv
from reference import rotate, WORD

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
METHODS = ["old.single", "new.single", "old.batch32", "new.batch32", "old.once", "new.once",
           "new.replace", "new.borrowed"]
SIZES = [1, 4, 16, 64, 256, 1024, 4096, 16384]


@lru_cache(None)
def reference(size, count):
    state = 0x12345678
    data = list(range(size))
    for _ in range(count):
        state = (state * 1664525 + 1013904223) & WORD
        data[state % size] = (state >> 24) + 65536
    result = 0
    for number in data:
        result = rotate(result, 5) ^ number
    return result


def run(cpu, reps, output):
    Path("bin").mkdir(exist_ok=True)
    for engine in ["old", "new"]:
        subprocess.run(["cargo", "build", "--release", "--locked", "--no-default-features",
                        "--features", engine + ",degree", "--bin", "degree", "--target-dir",
                        "target/clean"], check=True)
        shutil.copyfile("target/clean/release/degree", "bin/degree-" + engine)
        shutil.copymode("target/clean/release/degree", "bin/degree-" + engine)
    jobs = [(size, method) for size in SIZES for method in METHODS]
    rng = random.Random(749827)
    with gzip.open(output, "wt") as f:
        for sample in range(reps):
            rng.shuffle(jobs)
            for size, variant in jobs:
                count = max(4096, min(524288, 2**24 // size))
                engine, method = variant.split(".")
                cmd = ["taskset", "-c", str(cpu), "bin/degree-" + engine, method, str(size), str(count)]
                checksum, ns = map(int, subprocess.check_output(cmd, text=True).split())
                assert checksum == reference(size, count)
                row = dict(sample=sample, degree=size, variant=variant, count=count,
                           checksum=checksum, ns=ns, cpu=cpu)
                print(json.dumps(row), file=f, flush=True)
            print(sample + 1, "/", reps, "checked", len(jobs), flush=True)


def analyze(folder):
    groups = {size: {m: [] for m in METHODS} for size in SIZES}
    with gzip.open(folder / "degree.jsonl.gz", "rt") as f:
        for line in f:
            r = json.loads(line)
            size, count = r["degree"], r["count"]
            assert r["checksum"] == reference(size, count)
            samples = groups[size][r["variant"]]
            assert len(samples) == r["sample"]
            samples.append(r["ns"] / count)
    rows = []
    for size, runs in groups.items():
        lengths = set(map(len, runs.values()))
        assert len(lengths) == 1 and 0 not in lengths
        rows.append(dict(degree=size, runs=lengths.pop(), **{m: median(v) for m, v in runs.items()}))
    write_csv(folder / "degree.csv", rows)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--cpu", type=int, default=min(os.sched_getaffinity(0)))
    p.add_argument("--reps", type=int, default=9)
    p.add_argument("--analyze-only", action="store_true")
    p.add_argument("--folder", type=Path, default=Path("results"))
    opts = p.parse_args()
    opts.folder.mkdir(exist_ok=True, parents=True)
    if not opts.analyze_only:
        run(opts.cpu, opts.reps, opts.folder / "degree.jsonl.gz")
    analyze(opts.folder)
