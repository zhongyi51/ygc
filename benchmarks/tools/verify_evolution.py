#!/usr/bin/env python3
"""Recompute the checked-in evolution study without modifying its source data."""
import argparse
import csv
import gzip
import json
import shutil
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

import analyze
import batch_positions
import evolution as ev
import evolution_report
import run


def identical(path, reference):
    if path.read_bytes() != reference.read_bytes():
        raise ValueError(f"Recomputed output differs from {reference}")


def simulations(base):
    folder = base / "callgrind"
    with (folder / "events.csv").open() as f:
        lines = list(csv.DictReader(f))
    seen = set()
    for rec in lines:
        case, engine = rec["workload"], rec["engine"]
        assert (case, engine) not in seen
        seen.add((case, engine))
        assert int(rec["checksum"]) == ev.expected(case, int(rec["iterations"]))
        report = (folder / f"{case}.{engine}.txt").read_text()
        total, = (line for line in report.splitlines() if "PROGRAM TOTALS" in line)
        # callgrind_annotate interleaves totals with percentages in parentheses.
        totals = [int(t.replace(",", "")) for t in total.split() if t[0].isdigit() and "%" not in t]
        assert totals == [int(rec[k]) for k in ("Ir", "Dr", "Dw", "D1mr", "D1mw")]
    assert seen == {(c, e) for c in set(ev.CASES)-{"leaf", "retain"} for e in ("before", "after")}
    print("Matched", len(lines), "Callgrind totals and independent checksums.")


def verify(base, report):
    simulations(base)
    total = 0
    hashes = {}
    with TemporaryDirectory() as temp:
        dest = Path(temp)
        for name, pairs in (
            ("main", []), ("replication", []), (".", [("before", "after")]),
            ("policy", [("eager", "after"), ("after", "us25"), ("after", "us75")]),
            ("worker", [("compiled", "concurrent"), ("after", "concurrent")]),
            ("one-cpu", [("compiled", "concurrent")]), ("thread", []),
            ("pool/app", []), ("pool/clock", []), ("pool", [("vector", "after")]),
        ):
            joined = {".": ("main", "replication"), "pool": ("pool/app", "pool/clock")}
            sources = [base / part for part in joined.get(name, (name,))]
            if name not in joined:
                info = json.loads((base / name / "manifest.json").read_text())
                assert not info["quick"] and info["batch"] == 512 and info["warmup_rounds"] == 3
                for rec in info["builds"].values():
                    for binary, desc in rec["binaries"].items():
                        assert hashes.setdefault(binary, desc) == desc
                total += (info["probes"] + info["reps"]) * len(info["cases"]) * len(info["engines"])
            subdir = dest / name
            ev.analyze(SimpleNamespace(combine=sources, out=subdir, compare=pairs,
                                       align_pools=name == "pool", bootstrap=5000))
            files = {p.name for p in subdir.glob("*.csv")}
            assert files and files == {p.name for p in (base / name).glob("*.csv")}, name
            for f in files:
                identical(subdir / f, base / name / f)
            print("Recomputed", name, sorted(files), flush=True)
        batch_positions.build(base, dest / "batches")
        for f in ("summary.csv", "positions.csv"):
            identical(dest / "batches" / f, base / "batches" / f)
        folder = dest / "cross"
        folder.mkdir()
        for suite, reps in (("auto", 15), ("probes", 9), ("borrowed", 11)):
            path = folder / (suite + ".jsonl.gz")
            shutil.copyfile(base / "cross" / path.name, path)
            jobs = {(engine, case, sample) for engine, case, _, _ in run.schedule(suite)
                    if suite == "borrowed" or
                    (case in run.CROSS and engine in ("old", "new", "go", "g1", "zgc", "v8"))
                    for sample in range(reps)}
            total += len(jobs)
            with gzip.open(path, "rt") as raw:
                for line in raw:
                    r = json.loads(line)
                    jobs.remove((r["engine"], r["case"], r["sample"]))
                    assert (r["count"], r["batch_size"], r["warm"]) == run.CASES[r["case"]]
                    assert r["warm_rounds"] == 3 and r["policy"] == "auto" and not r["threshold"]
            assert not jobs
            analyze.analyze(folder, suite, False)
        for p in (base / "cross").glob("*.csv"):
            identical(folder / p.name, p)
        output = dest / "evolution.html"
        evolution_report.build(dest, output)
        identical(output, report)
        print("Verified", total, "process records. All tables and report match byte for byte.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, default=ev.ROOT / "results/evolution")
    parser.add_argument("--report", type=Path, default=ev.ROOT.parent / "docs/evolution.html")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Python assertions are required.")
    verify(args.base, args.report)
