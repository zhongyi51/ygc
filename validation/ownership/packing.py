#!/usr/bin/env python3
"""Check the publication hot spot separately, including child page faults."""
import argparse
import csv
import gzip
import json
from pathlib import Path
import random
from statistics import median
import subprocess

from build import DEFAULT, ROOT, compile_variant, digest, execute
from isolate import CASES as LOCK_CASES
from run import SEED, job, m, verify
from tables import DRAWS, compact, fmt, ratio, save

CASES = (*LOCK_CASES, ("sync", "graph"))
LABELS = ("core", "extend", "copy")
REPS = 21


def binary(name):
    return "lab-core" if name == "core" else "lab-pack-" + name


def build(work):
    source = ROOT / "benchmarks/tools/rss.c"
    stmt = "    return WEXITSTATUS(status);"
    text = source.read_text()
    assert text.count(stmt) == 1
    # Only change the wrapper after wait4 returns. Resource use includes
    # warmup, all threads, request handling and the final drain.
    code = text.replace(stmt, r'''    printf("FAULTS %ld %ld %ld %ld\n",
           usage.ru_minflt, usage.ru_majflt, usage.ru_nvcsw, usage.ru_nivcsw);
''' + stmt)
    exe = work / "bin/rss-faults"
    execute(["cc", "-O2", "-x", "c", "-", "-o", exe], input=code.encode())
    file = work / "packing.json"
    cached = json.loads(file.read_text())["variants"] if file.exists() else {}
    core = json.loads((work / "build.json").read_text())["variants"]["core"]
    record = dict(rss=digest(exe), source=digest(source), variants={"core": core})
    for name in LABELS[1:]:
        record["variants"][name] = compile_variant(work, core["revision"], "pack-" + name,
                                                   False, cached.get(name))
        file.write_text(json.dumps(record, indent=2) + "\n")


def order(rep):
    rng = random.Random(SEED + 3000 + rep)
    groups = list(CASES)
    rng.shuffle(groups)
    for group, case in groups:
        variants = list(LABELS)
        rng.shuffle(variants)
        for name in variants:
            yield group, case, name


def launch(group, case, name, cpus, quick):
    j = job(group, case, name, quick)
    argv = m.cmd(j, cpus)
    argv[3], argv[4] = m.BIN / "rss-faults", m.BIN / binary(name)
    before = m.throttled()
    txt = subprocess.check_output(argv, text=True, env=m.environment(j), timeout=120)
    elapsed = m.throttled() - before
    record = m.parse(j, txt)
    (line,) = (s for s in txt.splitlines() if s.startswith("FAULTS "))
    record.update(group=group, scenario=case, variant=name, throttled_us=elapsed,
                  faults=list(map(int, line.split()[1:])))
    verify(record, quick)
    return record


def audit(record, config):
    variants = record["variants"]
    core = config["build"]["variants"]["core"]
    assert record["source"] == digest(ROOT / "benchmarks/tools/rss.c")
    assert set(variants) == set(LABELS) and variants["core"] == core
    assert all(v["revision"] == core["revision"] for v in variants.values())
    assert len({v["binaries"][binary(k)] for k, v in variants.items()}) == len(LABELS)


def collect(work, out, config):
    record = json.loads((work / "packing.json").read_text())
    audit(record, config)
    file = out / "packing.json"
    if file.exists():
        assert json.loads(file.read_text()) == record
    else:
        file.write_text(json.dumps(record, indent=2) + "\n")
    m.BIN = work / "bin"
    assert digest(m.BIN / "rss-faults") == record["rss"]
    for name, v in record["variants"].items():
        assert digest(m.BIN / binary(name)) == v["binaries"][binary(name)]
    for key in order(0):
        launch(*key, config["cpus"], True)
    print("Transfer preflight passed", flush=True)
    for rep in range(1, REPS + 1):
        final = out / f"pack-{rep:02}.jsonl.gz"
        if final.exists():
            continue
        tmp = final.with_suffix(".partial")
        with gzip.open(tmp, "wt", compresslevel=2) as f:
            for pos, key in enumerate(order(rep)):
                r = launch(*key, config["cpus"], False)
                r.update(rep=rep, position=pos)
                f.write(json.dumps(r, separators=(",", ":")) + "\n")
        tmp.replace(final)
        print(final.name, flush=True)


def unpack(out, check):
    rows, hashes = [], []
    for rep in range(1, REPS + 1):
        path = out / f"pack-{rep:02}.jsonl.gz"
        hashes.append(dict(file=path.name, sha256=digest(path)))
        with gzip.open(path, "rt") as f:
            for pos, (key, r) in enumerate(zip(order(rep), map(json.loads, f), strict=True)):
                assert key == (r["group"], r["scenario"], r["variant"])
                assert (r["rep"], r["position"]) == (rep, pos)
                verify(r, False)
                minor, major, vol, invol = r["faults"]
                rows.append(dict(compact(r), minflt=minor, majflt=major, nvcsw=vol, nivcsw=invol))
    save(out / "packing-sha256.csv", hashes, check)
    save(out / "packing-runs.csv", rows, check)


def summarize(out, check):
    series = {k: [] for k in order(1)}
    with (out / "packing-runs.csv").open() as f:
        rows = csv.DictReader(f)
        for rep in range(1, REPS + 1):
            for pos, (group, case, name) in enumerate(order(rep)):
                r = next(rows)
                j = job(group, case, name, False)
                assert (r["group"], r["scenario"], r["variant"]) == (group, case, name)
                assert (int(r["rep"]), int(r["position"])) == (rep, pos)
                assert int(r["n"]) == j.count // j.batch_size and int(r["count"]) == j.count
                assert int(r["checksum"]) == m.expected(m.family(case), j.count, j.tasks, j.mode == "sync")
                assert int(r["reclaimed"]) == m.allocations(case, j.count, j.tasks, j.mode == "sync")
                assert r["p99_us"] == r[r["latency"] + "_p99_us"]
                ns = int(r["wall_ns"]) + int(r["drain_ns"])
                assert int(r["minflt"]) > 0 and int(r["majflt"]) >= 0
                series[group, case, name].append(dict(
                    mops=j.count * 1000/ns, p99_us=float(r["p99_us"]), rss_mib=int(r["rss_kib"])/1024,
                    minflt=int(r["minflt"]), majflt=int(r["majflt"]), nvcsw=int(r["nvcsw"]),
                    nivcsw=int(r["nivcsw"]), cpu_ms=int(r["cpu_ns"])/1e6,
                    drain_ms=int(r["drain_ns"])/1e6, pages=int(r["pages"])))
        assert next(rows, None) is None
    rng = random.Random(SEED + 3000)
    draws = [rng.choices(range(REPS), k=REPS) for _ in range(DRAWS)]
    medians, effects = [], []
    for mode, case in CASES:
        for name in LABELS:
            obs = series[mode, case, name]
            summary = {k: fmt(median(r[k] for r in obs)) for k in obs[0]}
            medians.append(dict(group=mode, scenario=case, variant=name, runs=REPS, **summary))
            if name != "core":
                for metric in ("mops", "p99_us", "rss_mib", "minflt"):
                    before = [r[metric] for r in series[mode, case, "core"]]
                    after = [r[metric] for r in obs]
                    change, lo, hi = ratio(before, after, draws)
                    effects.append(dict(group=mode, scenario=case, reference="core", variant=name,
                                        metric=metric, change_pct=change, lo95_pct=lo, hi95_pct=hi))
    save(out / "packing.csv", medians, check)
    save(out / "packing-paired.csv", effects, check)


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
        audit(json.loads((args.out / "packing.json").read_text()), config)
        check = args.action.startswith("verify")
        if args.action != "verify-tables":
            unpack(args.out, check)
        summarize(args.out, check)
        print(f"Validated {REPS * len(list(order(1)))} transfer runs")
