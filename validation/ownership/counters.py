#!/usr/bin/env python3
"""Count which ownership optimizations apply, in separate diagnostic processes."""
import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path
import random
from statistics import median
import subprocess

from build import DEFAULT, compile_variant, digest
from run import MODES, SEED, job, m, verify_lab
from tables import save

REPS = 9
CASES = [(mode, c) for mode in ("sync", "multi", "service") for c in MODES[mode] if c != "timer"]


def prepare(work, rev):
    (work / "bin").mkdir(parents=True, exist_ok=True)
    record = compile_variant(work, rev, "counters", sampler=False)
    (work / "counters.json").write_text(json.dumps(record, indent=2) + "\n")


def order():
    rng = random.Random(SEED)
    for rep in range(1, REPS + 1):
        rows = CASES.copy()
        rng.shuffle(rows)
        for mode, case in rows:
            yield rep, mode, case


def collect(work, out, config):
    record = json.loads((work / "counters.json").read_text())
    assert record["revision"] == config["build"]["variants"]["core"]["revision"]
    m.BIN = work / "bin"
    assert digest(m.BIN / "rss") == config["build"]["rss"]
    binary = m.BIN / "lab-counters"
    assert digest(binary) == record["binaries"][binary.name]
    rows = []
    for rep, mode, case in order():
        j = job(mode, case, "core", quick=False)
        cmd = m.cmd(j, config["cpus"])
        cmd[4] = binary
        txt = subprocess.check_output(cmd, text=True, env=m.environment(j), timeout=180)
        r = m.parse(j, txt)
        verify_lab(r, j, case, "core")
        (event,) = (line for line in txt.splitlines() if line.startswith("EVENTS "))
        closed, swapped, empty, partial = map(int, event.split()[1:])
        rows.append(dict(rep=rep, group=mode, scenario=case, checksum=r["checksum"],
                         reclaimed=r["reclaimed"], closed=closed, swapped=swapped,
                         new_pages=r["pages"], empty=empty, partial=partial))
        if len(rows) % len(CASES) == 0:
            print(f"Diagnostic repetition {rep}/{REPS}", flush=True)
    save(out / "counter-runs.csv", rows, False)
    (out / "counters.json").write_text(json.dumps(record, indent=2) + "\n")


def summarize(out, config, check):
    record = json.loads((out / "counters.json").read_text())
    assert record["revision"] == config["build"]["variants"]["core"]["revision"]
    series = defaultdict(list)
    with (out / "counter-runs.csv").open() as file:
        for r, (rep, mode, case) in zip(csv.DictReader(file), order(), strict=True):
            j = job(mode, case, "core", quick=False)
            assert (int(r["rep"]), r["group"], r["scenario"]) == (rep, mode, case)
            assert int(r["checksum"]) == m.expected(m.family(case), j.count, j.tasks, j.mode == "sync")
            n = m.allocations(case, j.count, j.tasks, j.mode == "sync")
            assert int(r["reclaimed"]) == n
            closed, swapped, new, empty, holes = (int(r[k]) for k in
                                                  ("closed", "swapped", "new_pages", "empty", "partial"))
            assert 0 <= closed <= n and 0 <= swapped <= n
            assert min(new, empty, holes) >= 0 and new + empty + holes > 0
            if case in ("graph", "graph-hot", "hub"):
                # Every graph vertex in this control owns a Vec buffer.
                assert closed == 0
            series[mode, case].append(dict(closed_pct=100*closed/n, swapped_pct=100*swapped/n,
                                           fresh=new, empty=empty, partial=holes,
                                           reuse_pct=100*(empty+holes)/(new+empty+holes)))
    summary = []
    for mode, case in CASES:
        samples = series[mode, case]
        row = dict(group=mode, scenario=case, runs=REPS)
        row.update({k: f"{median(r[k] for r in samples):.6f}" for k in samples[0]})
        summary.append(row)
    save(out / "counters.csv", summary, check)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("action", choices=("build", "collect", "verify"))
    ap.add_argument("--work", type=Path, default=DEFAULT)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--rev", default="HEAD")
    args = ap.parse_args()
    if args.action == "build":
        prepare(args.work.resolve(), args.rev)
    else:
        if args.out is None:
            ap.error("--out required for data")
        config = json.loads((args.out / "settings.json").read_text())
        if args.action == "collect":
            collect(args.work.resolve(), args.out, config)
        summarize(args.out, config, args.action == "verify")
