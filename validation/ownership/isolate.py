#!/usr/bin/env python3
"""Internal lock controls using the original core and internal executables."""
import argparse
import csv
import gzip
import json
from pathlib import Path
import random
from statistics import median
import subprocess

from build import DEFAULT, compile_variant, digest
from isolate_edits import SITES, VARIANTS
from run import SEED, job, m, verify
from tables import DRAWS, compact, fmt, ratio, save

CASES = (("sync", "vm"), ("multi", "vm"), ("multi", "vm-borrow"), ("multi", "graph"),
         ("multi", "graph-hot"), ("multi", "hub"), ("light", "vm"), ("service", "vm"))
NAMES = ("core", "internal", *VARIANTS[:-1])
REPS = 21
OBS = 7


def build(work):
    original = json.loads((work / "build.json").read_text())["variants"]
    rev = original["core"]["revision"]
    file = work / "isolate.json"
    cache = json.loads(file.read_text()) if file.is_file() else {}
    variants = {v: original[v] for v in ("core", "internal")}
    for name in VARIANTS:
        print("Building", name, flush=True)
        variants[name] = compile_variant(work, rev, "isolate-" + name, False, cache.get(name))
        file.write_text(json.dumps(variants, indent=2) + "\n")


def order(rep, diagnostic):
    rng = random.Random(SEED + 1000 + rep)
    cases = list(CASES)
    rng.shuffle(cases)
    for mode, case in cases:
        names = ["events"] if diagnostic else list(NAMES)
        rng.shuffle(names)
        for name in names:
            yield mode, case, name


def rounds():
    for test, n, diag in (("locks", REPS, False), ("misses", OBS, True)):
        for i in range(1, n+1):
            yield f"{test}-{i:02}.jsonl.gz", i, diag


def audit(record, settings):
    control = settings["build"]["variants"]
    assert set(record) == set(NAMES) | {"events"}
    assert all(row["revision"] == control["core"]["revision"] for row in record.values())
    for name in ("core", "internal"):
        assert record[name] == control[name]
    binaries = [v for r in record.values() for v in r["binaries"].values()]
    assert len(binaries) == len(set(binaries))


def binary(name):
    return ("lab-" if name in ("core", "internal") else "lab-isolate-") + name


def collect(work, out, settings):
    record = json.loads((work / "isolate.json").read_text())
    audit(record, settings)
    path = out / "isolate.json"
    if path.exists():
        assert record == json.loads(path.read_text())
    else:
        path.write_text(json.dumps(record, indent=2) + "\n")
    m.BIN = work / "bin"
    assert digest(m.BIN / "rss") == settings["build"]["rss"]
    for name, variant in record.items():
        bin_name = binary(name)
        assert digest(m.BIN / bin_name) == variant["binaries"][bin_name]
    for file, rep, diag in rounds():
        path = out / file
        if path.exists():
            continue
        partial = path.with_suffix(".partial")
        with gzip.open(partial, "wt", compresslevel=2) as fp:
            for pos, (mode, case, name) in enumerate(order(rep, diag)):
                j = job(mode, case, name, quick=False)
                cmd = m.cmd(j, settings["cpus"])
                cmd[4] = m.BIN / binary(name)
                before = m.throttled()
                txt = subprocess.check_output(cmd, text=True, env=m.environment(j), timeout=180)
                row = m.parse(j, txt)
                row.update(group=mode, scenario=case, variant=name, rep=rep, position=pos,
                           throttled_us=m.throttled()-before)
                verify(row, False)
                if diag:
                    (line,) = (s for s in txt.splitlines() if s.startswith("EVENTS "))
                    row["events"] = list(map(int, line.split()[1:]))
                fp.write(json.dumps(row, separators=(",", ":")) + "\n")
        partial.replace(path)
        print(file, flush=True)


def reduce_raw(out, check):
    hashes, data, counts = [], [], []
    for file, rep, diag in rounds():
        path = out / file
        hashes.append(dict(file=file, sha256=digest(path)))
        with gzip.open(path, "rt") as fp:
            records = zip(order(rep, diag), map(json.loads, fp), strict=True)
            for pos, (key, r) in enumerate(records):
                assert key == (r["group"], r["scenario"], r["variant"])
                assert (rep, pos) == (r["rep"], r["position"])
                verify(r, False)
                if diag:
                    fields = list(SITES) + [s+"_pending" for s in SITES]
                    counts.append(dict(rep=rep, group=key[0], scenario=key[1],
                                       checksum=r["checksum"], reclaimed=r["reclaimed"],
                                       **dict(zip(fields, r["events"], strict=True))))
                else:
                    data.append(compact(r))
    save(out / "isolate-sha256.csv", hashes, check)
    save(out / "isolate-runs.csv", data, check)
    save(out / "miss-runs.csv", counts, check)


def summarize(out, check):
    rng = random.Random(SEED + 1000)
    draws = [rng.choices(range(REPS), k=REPS) for _ in range(DRAWS)]
    groups = {(m, c, n): [] for m, c in CASES for n in (*NAMES, "events")}
    for file, n, diag in (("isolate-runs", REPS, False), ("miss-runs", OBS, True)):
        with (out / (file + ".csv")).open() as fp:
            rows = csv.DictReader(fp)
            for rep in range(1, n+1):
                for pos, (mode, case, name) in enumerate(order(rep, diag)):
                    r = next(rows)
                    j = job(mode, case, name, False)
                    assert (int(r["rep"]), r["group"], r["scenario"]) == (rep, mode, case)
                    sync = j.mode == "sync"
                    assert int(r["reclaimed"]) == m.allocations(case, j.count, j.tasks, sync)
                    assert int(r["checksum"]) == m.expected(m.family(case), j.count, j.tasks, sync)
                    if diag:
                        for key in SITES:
                            assert 0 <= int(r[key + "_pending"]) <= int(r[key])
                        values = {k: int(v) for k, v in r.items() if k.removesuffix("_pending") in SITES}
                    else:
                        assert int(r["position"]) == pos and r["variant"] == name
                        assert int(r["n"]) == j.count // j.batch_size and int(r["count"]) == j.count
                        total = int(r["wall_ns"]) + int(r["drain_ns"])
                        values = dict(mops=j.count * 1000/total, p99_us=float(r["p99_us"]),
                                      cpu_ms=int(r["cpu_ns"])/1e6, rss_mib=int(r["rss_kib"])/1024,
                                      pages=int(r["pages"]), drain_ms=int(r["drain_ns"])/1e6)
                        assert values["p99_us"] == float(r[r["latency"]+"_p99_us"])
                    groups[mode, case, name].append(values)
            assert next(rows, None) is None
    medians, effects, counts = [], [], []
    for (mode, case, name), rows in groups.items():
        summary = {key: fmt(median(r[key] for r in rows)) for key in rows[0]}
        if name == "events":
            counts.append(dict(group=mode, scenario=case, runs=len(rows), **summary))
            continue
        medians.append(dict(group=mode, scenario=case, variant=name, runs=len(rows), **summary))
        if name == "core":
            continue
        ref = "internal" if name.startswith("internal-") else "core"
        for metric in ("mops", "p99_us", "rss_mib"):
            before = [r[metric] for r in groups[mode, case, ref]]
            after = [r[metric] for r in rows]
            point, low, high = ratio(before, after, draws)
            effects.append(dict(group=mode, scenario=case, reference=ref, variant=name, metric=metric,
                                change_pct=point, lo95_pct=low, hi95_pct=high))
    save(out / "isolate.csv", medians, check)
    save(out / "isolate-paired.csv", effects, check)
    save(out / "misses.csv", counts, check)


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
        audit(json.loads((args.out / "isolate.json").read_text()), config)
        check = args.action.startswith("verify")
        if args.action != "verify-tables":
            reduce_raw(args.out, check)
        summarize(args.out, check)
        print(f"Validated {REPS*len(CASES)*len(NAMES)} lock runs and {OBS*len(CASES)} diagnostic runs")
