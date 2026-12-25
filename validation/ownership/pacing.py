#!/usr/bin/env python3
"""Change where callers await capacity. No changes to the collector or work."""
import argparse
import csv
from dataclasses import asdict, replace
import gzip
import json
from pathlib import Path
import random
from statistics import median
import subprocess

from build import DEFAULT, compile_variant, digest
from run import ALL, SEED, job, m, verify_lab
from tables import DRAWS, compact, fmt, ratio, save

REPS = 21
MODES = {"multi": ALL, "service": ("vm", "hub"), "half": ("vm", "hub")}
PERIOD = {"multi": 0, "service": 2560, "half": 5120}
# (engine passed to the lab, maximum number of active handlers, 0 = unlimited)
SCHEDULES = {s: (s, 0) for s in ("bg", "budget", "sliced", "paced-slice")}
REQUESTS = {**SCHEDULES, "limit16": ("bg", 16), "limit64": ("bg", 64), "paced64": ("paced-slice", 64)}


def build(work):
    rev = json.loads((work / "build.json").read_text())["variants"]["core"]["revision"]
    file = work / "arrivals.json"
    cached = json.loads(file.read_text()) if file.exists() else None
    record = compile_variant(work, rev, "arrivals", False, cached)
    file.write_text(json.dumps(record, indent=2) + "\n")


def matrix():
    for group, cases in MODES.items():
        for case in cases:
            yield group, case, tuple(SCHEDULES if group == "multi" else REQUESTS)


def order(rep):
    rng = random.Random(SEED + 2000 + rep)
    series = list(matrix())
    rng.shuffle(series)
    for group, case, labels in series:
        trials = list(labels)
        rng.shuffle(trials)
        for variant in trials:
            yield group, case, variant


def task(group, case, variant, quick=False):
    j = job("multi" if group == "multi" else "service", case, "core", quick)
    return replace(j, engine=REQUESTS[variant][0])


def verify(r, group, case, variant, quick=False):
    j = task(group, case, variant, quick)
    assert all(r[k] == v for k, v in asdict(j).items())
    assert r["period_us"] == PERIOD[group] and r["limit"] == REQUESTS[variant][1]
    assert r["pace_requests"] == 0 or j.engine in ("budget", "paced-slice")
    verify_lab(r, j, case, "core", quick)


def launch(group, case, variant, cpus, quick=False):
    j = task(group, case, variant, quick)
    env = m.environment(j)
    argv = m.cmd(j, cpus)
    us, n = PERIOD[group], REQUESTS[variant][1]
    if us:
        env.update(YGC_BURST_US=str(us), YGC_INFLIGHT=str(n))
    argv[4] = m.BIN / ("lab-arrivals" if us else "lab-core")
    before = m.throttled()
    txt = subprocess.check_output(argv, text=True, env=env, timeout=120)
    elapsed = m.throttled() - before
    if us:
        lines = txt.splitlines()
        assert f"PERIOD 16 {us}" in lines and f"LIMITS {n} default" in lines
    r = m.parse(j, txt)
    r.update(group=group, scenario=case, variant=variant, period_us=us, limit=n, throttled_us=elapsed)
    verify(r, group, case, variant, quick)
    return r


def path_for(out, rep):
    return out / f"pacing-{rep:02}.jsonl.gz"


def audit(info, control):
    assert info["revision"] == control["revision"]
    assert set(info["binaries"]) == {"lab-arrivals"}
    assert info["binaries"]["lab-arrivals"] != control["binaries"]["lab-core"]
    assert info["rust_inputs"] != control["rust_inputs"]


def collect(work, out, config):
    info = json.loads((work / "arrivals.json").read_text())
    control = config["build"]["variants"]["core"]
    audit(info, control)
    m.BIN = work / "bin"
    assert digest(m.BIN / "rss") == config["build"]["rss"]
    for data, name in ((control, "lab-core"), (info, "lab-arrivals")):
        assert digest(m.BIN / name) == data["binaries"][name]
    path = out / "arrivals.json"
    if path.exists():
        assert json.loads(path.read_text()) == info
    else:
        path.write_text(json.dumps(info, indent=2) + "\n")
    for row in order(0):
        launch(*row, config["cpus"], quick=True)
    print("Pacing preflight passed", flush=True)
    for rep in range(1, REPS + 1):
        final = path_for(out, rep)
        if final.exists():
            continue
        tmp = final.with_suffix(".partial")
        with gzip.open(tmp, "wt", compresslevel=2) as f:
            for pos, row in enumerate(order(rep)):
                r = launch(*row, config["cpus"])
                r.update(rep=rep, position=pos)
                f.write(json.dumps(r, separators=(",", ":")) + "\n")
        tmp.replace(final)
        print(final.name, flush=True)


def unpack(out, check):
    files, rows = [], []
    for rep in range(1, REPS + 1):
        path = path_for(out, rep)
        files.append(dict(file=path.name, sha256=digest(path)))
        with gzip.open(path, "rt") as f:
            for pos, (key, r) in enumerate(zip(order(rep), map(json.loads, f), strict=True)):
                assert key == (r["group"], r["scenario"], r["variant"])
                assert (rep, pos) == (r["rep"], r["position"])
                verify(r, *key)
                # The main runner also uses "service" for requests at the
                # default period. Both rates use the same latency definition.
                line = compact({**r, "group": "service"} if key[0] == "half" else r)
                line["group"] = key[0]
                rows.append(dict(line, period_us=r["period_us"], limit=r["limit"],
                                 pace_requests=r["pace_requests"], slices=r["slices"]))
    save(out / "pacing-sha256.csv", files, check)
    save(out / "pacing-runs.csv", rows, check)


def read_rows(out):
    series = {key: [] for key in order(1)}
    with (out / "pacing-runs.csv").open() as f:
        rows = csv.DictReader(f)
        for rep in range(1, REPS + 1):
            for pos, (group, case, variant) in enumerate(order(rep)):
                r = next(rows)
                assert (int(r["rep"]), int(r["position"])) == (rep, pos)
                assert (r["group"], r["scenario"], r["variant"]) == (group, case, variant)
                j = task(group, case, variant)
                assert all(int(r[k]) == getattr(j, k) for k in ("count", "tasks", "batch_size", "workers"))
                assert int(r["period_us"]) == PERIOD[group] and int(r["limit"]) == REQUESTS[variant][1]
                assert int(r["checksum"]) == m.expected(m.family(case), j.count, j.tasks, False)
                assert int(r["reclaimed"]) == m.allocations(case, j.count, j.tasks, False)
                assert int(r["n"]) == j.count // j.batch_size
                assert r["latency"] == ("round" if group == "multi" else "deadline")
                assert r["p99_us"] == r[r["latency"] + "_p99_us"]
                assert int(r["pace_requests"]) == 0 or j.engine in ("budget", "paced-slice")
                assert int(r["slices"]) == 0 or j.engine in ("sliced", "paced-slice")
                total = int(r["wall_ns"]) + int(r["drain_ns"])
                rate = 1000 * j.count / total if group == "multi" else 1e9 * j.tasks / total
                series[group, case, variant].append(dict(
                    rate=rate, p99_us=float(r["p99_us"]), rss_mib=int(r["rss_kib"])/1024,
                    cpu_ms=int(r["cpu_ns"])/1e6, pending_mib=int(r["pending_bytes"])/2**20,
                    drain_ms=int(r["drain_ns"])/1e6, pace_requests=int(r["pace_requests"]),
                    slices=int(r["slices"]), queue_p99_us=float(r["queue_p99_us"]),
                    deadline_p99_us=float(r["deadline_p99_us"])))
        assert next(rows, None) is None
    return series


def summarize(out, check):
    series = read_rows(out)
    rng = random.Random(SEED + 2000)
    draws = [rng.choices(range(REPS), k=REPS) for _ in range(DRAWS)]
    medians, effects = [], []
    for group, case, names in matrix():
        for name in names:
            rows = series[group, case, name]
            summary = {key: fmt(median(r[key] for r in rows)) for key in rows[0]}
            medians.append(dict(group=group, scenario=case, variant=name, runs=REPS,
                                period_us=PERIOD[group], limit=REQUESTS[name][1], **summary))
            # Include both edges of each factorial comparison.
            refs = {"bg": (), "paced-slice": ("bg", "budget", "sliced"),
                    "paced64": ("bg", "paced-slice", "limit64")}.get(name, ("bg",))
            for ref in refs:
                for k in ("rate", "p99_us", "rss_mib"):
                    a = [r[k] for r in series[group, case, ref]]
                    b = [r[k] for r in rows]
                    point, low, high = ratio(a, b, draws)
                    effects.append(dict(group=group, scenario=case, reference=ref, variant=name,
                                        metric=k, change_pct=point, lo95_pct=low, hi95_pct=high))
    save(out / "pacing.csv", medians, check)
    save(out / "pacing-paired.csv", effects, check)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("action", choices=("build", "collect", "analyze", "verify", "verify-tables"))
    ap.add_argument("--work", type=Path, default=DEFAULT)
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    assert __debug__
    if args.action == "build":
        build(args.work.resolve())
    else:
        if args.out is None:
            ap.error("--out required for data")
        config = json.loads((args.out / "settings.json").read_text())
        if args.action == "collect":
            collect(args.work.resolve(), args.out, config)
        audit(json.loads((args.out / "arrivals.json").read_text()), config["build"]["variants"]["core"])
        check = args.action.startswith("verify")
        if args.action != "verify-tables":
            unpack(args.out, check)
        summarize(args.out, check)
        print(f"Validated {REPS * len(list(order(1)))} pacing and admission runs")
