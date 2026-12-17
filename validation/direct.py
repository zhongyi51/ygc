#!/usr/bin/env python3
"""Control experiment. Only ygc/concurrent differs between the two dependencies."""
import argparse
import csv
import gzip
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import shutil
from statistics import median

from compare import CASES, LAB, SEED, TARGET, measure, p99, table

FLAGS = {"local": "facade", "concurrent": "facade,api/concurrent"}


def build():
    TARGET.mkdir(parents=True, exist_ok=True)
    binaries = {}
    for mode, flags in FLAGS.items():
        args = ["--locked", "--no-default-features", "--features", flags]
        meta = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--format-version=1", *args], cwd=LAB
        ))
        names = {p["id"]: p["name"] for p in meta["packages"]}
        resolved = {names[n["id"]]: n["features"] for n in meta["resolve"]["nodes"]
                    if names[n["id"]] in ("ygc", "ygc-shared")}
        expected = {"ygc": ["default", "derive"]}
        if mode == "concurrent":
            expected = {"ygc": ["concurrent", "default", "derive"], "ygc-shared": []}
        assert resolved == expected, resolved
        subprocess.run(
            ["cargo", "build", "--release", "--example", "direct", *args],
            cwd=LAB, env=dict(os.environ, CARGO_TARGET_DIR=str(LAB / "target")), check=True,
        )
        dst = TARGET / f"direct-{mode}"
        shutil.copy2(LAB / "target/release/examples/direct", dst)
        binaries[mode] = dict(features=resolved, sha256=hashlib.sha256(dst.read_bytes()).hexdigest())
    return binaries


def plan():
    return [(j, m) for j in measure.jobs("sync") if j.engine == "tls" and j.case in CASES
            for m in FLAGS]


def execute(out, reps, cpus):
    env = dict(binaries=build(), reps=reps, cpus=cpus, seed=SEED,
               rustc=subprocess.check_output(["rustc", "-Vv"], text=True).strip())
    out.mkdir(exist_ok=True, parents=True)
    (out / "direct-env.json").write_text(json.dumps(env, indent=2) + "\n")
    rng = random.Random(SEED)
    series = plan()
    # Populate the independent oracle before timing any process.
    for job, _ in series:
        measure.expected(measure.family(job.case), job.count, 1, True)
    with gzip.open(out / "direct.jsonl.gz", "wt") as f:
        for rep in range(1, reps + 1):
            rng.shuffle(series)
            for job, mode in series:
                argv = ["taskset", "-c", cpus, TARGET / f"direct-{mode}",
                        job.case, str(job.count), str(job.batch_size)]
                pre = measure.throttled()
                data = subprocess.check_output(argv, text=True, timeout=180, env=measure.environment(job))
                throttle = measure.throttled() - pre
                head, values = data.splitlines()
                shared, checksum, wall, drain = head.split()
                assert shared == str(mode == "concurrent").lower()
                f.write(json.dumps(dict(
                    case=job.case, backend=mode, rep=rep, checksum=int(checksum),
                    wall_ns=int(wall), drain_ns=int(drain), throttled_us=throttle,
                    samples=list(map(int, values.split())),
                ), separators=(",", ":")) + "\n")
            print(f"Finished {rep}/{reps}", flush=True)


def check_samples(out, jobs, verify):
    rows = []
    with gzip.open(out / "direct.jsonl.gz", "rt") as f:
        for line in f:
            row = json.loads(line)
            key = row["case"], row["backend"]
            job = jobs[key]
            batches = row.pop("samples")
            assert len(batches) * job.batch_size == job.count
            assert 0 < sum(batches) <= row["wall_ns"]
            assert row["checksum"] == measure.expected(measure.family(job.case), job.count, 1, True)
            row.update(ops=job.count, batch=job.batch_size,
                       total_ms=(row["wall_ns"] + row["drain_ns"]) / 1e6,
                       batch_p99_us=p99(batches))
            rows.append(row)
    table(out / "direct.csv", rows, check=verify)


def check(out, verify, tables_only):
    env = json.loads((out / "direct-env.json").read_text())
    jobs = {(job.case, mode): job for job, mode in plan()}
    if not tables_only:
        check_samples(out, jobs, verify)
    assert env["binaries"]["local"]["features"] == {"ygc": ["default", "derive"]}
    assert env["binaries"]["concurrent"]["features"] == {
        "ygc": ["concurrent", "default", "derive"], "ygc-shared": [],
    }
    missing = {(*k, r) for k in jobs for r in range(1, env["reps"] + 1)}
    groups = {}
    with (out / "direct.csv").open() as f:
        rows = list(csv.DictReader(f))
    for row in rows:
        key = row["case"], row["backend"]
        job = jobs[key]
        missing.remove((*key, int(row["rep"])))
        assert (int(row["ops"]), int(row["batch"])) == (job.count, job.batch_size)
        assert int(row["checksum"]) == measure.expected(measure.family(job.case), job.count, 1, True)
        assert float(row["total_ms"]) == (int(row["wall_ns"]) + int(row["drain_ns"])) / 1e6
        assert float(row["batch_p99_us"]) > 0
        groups.setdefault(key, []).append(row)
    assert not missing
    summary = []
    for case in CASES:
        times = {}
        p99s = {}
        for mode in FLAGS:
            data = groups[case, mode]
            times[mode] = median(float(r["total_ms"]) for r in data)
            p99s[mode] = median(float(r["batch_p99_us"]) for r in data)
        summary.append(dict(
            case=case, n=env["reps"], local_ms=times["local"], concurrent_ms=times["concurrent"],
            ratio=round(times["concurrent"] / times["local"], 4),
            local_batch_p99_us=p99s["local"], concurrent_batch_p99_us=p99s["concurrent"],
        ))
    table(out / "direct-medians.csv", summary, check=verify or tables_only)
    print(f"Checked {len(rows)} direct feature runs.")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Use Python assertions for the independent oracle")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=TARGET / "results")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--verify", action="store_true")
    mode.add_argument("--verify-tables", action="store_true")
    parser.add_argument("--reps", type=int, default=21)
    parser.add_argument("--cpus")
    args = parser.parse_args()
    if not args.verify and not args.verify_tables:
        assert args.reps > 0
        execute(args.out, args.reps, args.cpus or ",".join(map(str, sorted(os.sched_getaffinity(0))[:4])))
    check(args.out, args.verify, args.verify_tables)
