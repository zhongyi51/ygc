#!/usr/bin/env python3
"""Recheck the run matrix, per-process data and paired confidence intervals."""
import argparse
from collections import defaultdict
import csv
import gzip
import io
import json
import math
from pathlib import Path
import random
from statistics import median

from build import BASE, PARKING, STOCK, NAMES, digest
from run import SEED, OPS, MODES, SERVICE, job, m, order, plan, verify, expected_allocations

KEYS = ("group", "scenario", "variant")
DRAWS = 5000


def rank(values, pct=99):
    return sorted(values)[(len(values) * pct + 99) // 100 - 1]


def save(path, rows, check):
    fp = io.StringIO()
    out = csv.DictWriter(fp, fieldnames=list(rows[0]), lineterminator="\n")
    out.writeheader()
    out.writerows(rows)
    if check:
        if path.read_text() != fp.getvalue():
            raise ValueError(f"Outdated {path.name}")
    else:
        path.write_text(fp.getvalue())


def compact(r):
    """Retain process boundaries and diagnostics, without large sample arrays."""
    mode = r["group"]
    values = {k: r[k] for k in (*KEYS, "rep", "position", "throttled_us")}
    if mode == "ops":
        return dict(values, **{k: ns/n for k, (n, ns) in r["ops"].items()})
    x = r["samples"]
    if mode == "sharing":
        return dict(values, n=len(x), ns=r["wall_ns"], batch=r["batch"], p99_us=rank(x)/1000)
    if mode == "convoy":
        first = sum(a < b for a, b in zip(x["probe"], x["hold"], strict=True))
        return dict(values, n=len(x["hold"]), ran_early=first, started_threads=r["started_threads"],
                    **{f"{k}_p{pct}_us": rank(x[k], pct)/1000
                       for k in ("hold", "probe", "readers") for pct in (50, 99)})
    name = "deadline" if mode in SERVICE else "round" if "round" in x else "batch"
    for key in ("count", "tasks", "workers", "batch_size", "checksum", "wall_ns", "drain_ns",
                "rss_kib", "process_cpu_us", "cpu_ns", "gc_ns", "publish_ns", "scan_ns", "mark_ns",
                "sweep_ns", "cycles", "majors", "examined", "reclaimed", "reclaimed_bytes", "edges",
                "pending_bytes", "pool_at_end", "pool_reserved", "pages", "moves", "cross_lane",
                "sent", "remote", "added", "invalidated", "busy", "pace_calls", "active_ns"):
        values[key] = r.get(key, "")
    for kind in ("batch", "resume", "round", "deadline", "driver", "queue", "young", "major", "force"):
        values[kind + "_p99_us"] = rank(x[kind]) / 1000 if x.get(kind) else ""
    automatic = x.get("young", []) + x.get("major", [])
    values["automatic_n"] = len(automatic)
    values["automatic_p99_us"] = rank(automatic)/1000 if automatic else ""
    return dict(values, latency=name, n=len(x[name]), p50_us=rank(x[name], 50)/1000,
                p99_us=rank(x[name])/1000, p999_us=sorted(x[name])[(999*len(x[name])+999)//1000-1]/1000)


def samples(out, env, check):
    rows = defaultdict(list)
    manifest = []
    for rep in range(1, env["reps"] + 1):
        path = out / f"samples-{rep:03}.jsonl.gz"
        manifest.append(dict(file=path.name, sha256=digest(path)))
        with gzip.open(path, "rt") as file:
            for pos, (key, r) in enumerate(zip(order(rep), map(json.loads, file), strict=True)):
                assert (*key, rep, pos) == (*(r[k] for k in KEYS), r["rep"], r["position"])
                verify(r, env["quick"])
                fields = compact(r)
                if key[0] in MODES:
                    fields["pace_requests"] = r.get("pace_requests", "")
                    fields["slices"] = r.get("slices", "")
                rows[key[0] if key[0] not in MODES else "work"].append(fields)
    save(out / "raw-sha256.csv", manifest, check)
    for name, items in rows.items():
        save(out / f"{name}-runs.csv", items, check)


def inputs(out, env):
    data = {}
    for name in ("work", "convoy", "ops", "sharing"):
        with (out / f"{name}-runs.csv").open() as f:
            for r in csv.DictReader(f):
                key = (int(r["rep"]), int(r["position"]))
                assert key not in data
                data[key] = r
    groups = defaultdict(list)
    for rep in range(1, env["reps"] + 1):
        for pos, key in enumerate(order(rep)):
            r = data.pop((rep, pos))
            assert key == tuple(r[k] for k in KEYS)
            assert int(r["throttled_us"]) >= 0
            mode, case, name = key
            if mode == "ops":
                values = {k: float(r[k]) for k in OPS}
            elif mode == "sharing":
                n = int(r["n"])
                assert n == 4 * (64 if env["quick"] else 2048) and int(r["batch"]) == 256
                values = dict(mops=n * 256 * 1000 / int(r["ns"]), p99_us=float(r["p99_us"]))
            elif mode == "convoy":
                assert int(r["n"]) == (32 if env["quick"] else 512)
                values = {k: float(v) for k, v in r.items() if k.endswith("_us") and "throttled" not in k}
                values["started_threads"] = int(r["started_threads"])
                assert values["started_threads"] >= 3
                values["early_pct"] = 100 * int(r["ran_early"]) / int(r["n"])
                assert 0 <= values["early_pct"] <= 100
            else:
                j = job(mode, case, name, env["quick"])
                for k in ("count", "tasks", "workers", "batch_size"):
                    assert getattr(j, k) == int(r[k])
                assert int(r["n"]) == j.count // j.batch_size
                assert int(r["checksum"]) == m.expected(m.family(case), j.count, j.tasks, j.mode == "sync")
                assert float(r["p99_us"]) == float(r[r["latency"] + "_p99_us"])
                assert float(r["p50_us"]) <= float(r["p99_us"]) <= float(r["p999_us"])
                total = int(r["wall_ns"]) + int(r["drain_ns"])
                values = dict(mops=j.count * 1000 / total, p99_us=float(r["p99_us"]),
                              p50_us=float(r["p50_us"]), p999_us=float(r["p999_us"]),
                              total_ms=total/1e6, wall_ms=int(r["wall_ns"])/1e6,
                              drain_ms=int(r["drain_ns"])/1e6, rss_mib=int(r["rss_kib"])/1024)
                if mode in SERVICE:
                    values["requests"] = j.tasks
                if mode != "direct":
                    n = expected_allocations(j, case, name)
                    assert n == int(r["reclaimed"])
                    for k in ("cpu", "gc", "publish", "scan", "mark", "sweep"):
                        values[k + "_ms"] = int(r[k + "_ns"]) / 1e6
                    for k in ("reclaimed", "examined", "edges", "pages", "cycles", "added",
                              "invalidated", "moves", "cross_lane", "remote", "sent", "busy", "pace_calls",
                              "pace_requests", "slices"):
                        values[k] = int(r[k])
                    assert mode == "paced" or values["pace_requests"] == values["slices"] == 0
                    values["pending_mib"] = int(r["pending_bytes"]) / 2**20
                    values["automatic_n"] = int(r["automatic_n"])
                    assert values["automatic_n"] <= min(8192, values["cycles"] - 1)
                    values["reserved_mib"] = int(r["pool_reserved"]) / 2**20
                    values["end_mib"] = int(r["pool_at_end"]) / 2**20
                    for kind in ("batch", "resume", "deadline", "driver", "queue", "round",
                                 "young", "major", "force", "automatic"):
                        field = kind + "_p99_us"
                        values[field] = float(r[field]) if r[field] else None
            assert all(v is None or math.isfinite(v) and v >= 0 for v in values.values())
            values["throttled"] = int(r["throttled_us"]) > 0
            groups[key].append(values)
    assert not data
    return groups


def fmt(value):
    return f"{value:.6f}" if value is not None else ""


def ratio(a, b, draws):
    point = 100 * (median(b) / median(a) - 1)
    delta = sorted(100 * (median([b[i] for i in ids]) / median([a[i] for i in ids]) - 1)
                   for ids in draws)
    return map(fmt, (point, delta[len(draws)//40-1], delta[39*len(draws)//40-1]))


def summary(out, groups, reps, check):
    rng = random.Random(SEED)
    draws = [rng.choices(range(reps), k=reps) for _ in range(DRAWS)]
    tables = defaultdict(list)
    effects = []
    for mode, case, names in plan():
        for name in names:
            rows = groups[mode, case, name]
            assert len(rows) == reps
            row = dict(group=mode, scenario=case, variant=name, runs=reps,
                       throttled_runs=sum(r["throttled"] for r in rows))
            if mode in MODES:
                row["requests_per_s"] = fmt(median(1e3*r["requests"]/r["total_ms"] for r in rows)) if mode in SERVICE else ""
            for k in rows[0]:
                if k == "throttled":
                    continue
                vals = [r[k] for r in rows if r[k] is not None]
                row[k] = fmt(median(vals)) if vals else ""
            tables["summary" if mode in MODES else mode].append(row)

        def compare(control, trial, metrics):
            before, after = groups[mode, case, control], groups[mode, case, trial]
            for k in metrics:
                a, b = [r[k] for r in before], [r[k] for r in after]
                if any(x is None or x == 0 for x in (*a, *b)):
                    assert k in ("deadline_p99_us", "automatic_p99_us")
                    continue
                change, low, high = ratio(a, b, draws)
                effects.append(dict(group=mode, scenario=case, reference=control, variant=trial,
                                    metric=k, before=fmt(median(a)), after=fmt(median(b)),
                                    change_pct=change, lo95_pct=low, hi95_pct=high))

        if mode == "convoy":
            for n in names[1:]:
                compare("core", n, ("probe_p99_us", "readers_p99_us"))
            compare("outer", "outer-await", ("probe_p99_us", "readers_p99_us"))
        else:
            measures = {"ops": OPS, "sharing": ("mops", "p99_us")}.get(mode, ("mops", "p99_us", "rss_mib"))
            if mode in MODES and mode != "direct":
                measures += ("cpu_ms", "automatic_p99_us")
                if mode != "sync" and mode not in SERVICE:
                    measures += ("deadline_p99_us",)
            for n in STOCK[1:]:
                compare("base", n, measures)
            compare("parking", "core", measures)
            for n in names[len(STOCK):]:
                compare("core", n, measures)
            if "await" in names:
                compare("cell", "await", measures)
            if "outer-await" in names:
                compare("outer", "outer-await", measures)
            if "padded" in names:
                compare("padded", "cell", measures)
    for key, rows in tables.items():
        fields = dict.fromkeys(k for r in rows for k in r)
        save(out / f"{key}.csv", [{k: r.get(k, "") for k in fields} for r in rows], check)
    save(out / "paired.csv", effects, check)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("mode", choices=("analyze", "verify", "verify-tables"))
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()
    env = json.loads((args.out / "settings.json").read_text())
    assert __debug__ and env["per_rep"] == len(list(order(1))) and env["seed"] == SEED
    variants = env["build"]["variants"]
    assert set(variants) == set(NAMES)
    binaries = [value for v in variants.values() for value in v["binaries"].values()]
    assert len(binaries) == len(set(binaries))
    revisions = {k: v["revision"] for k, v in variants.items()}
    assert revisions.pop("base") == BASE and revisions.pop("parking") == PARKING
    assert len(set(revisions.values())) == 1
    check = args.mode != "analyze"
    if args.mode != "verify-tables":
        samples(args.out, env, check)
    summary(args.out, inputs(args.out, env), env["reps"], check)
    print(f"Validated {env['reps'] * env['per_rep']} fresh processes")


if __name__ == "__main__":
    main()
