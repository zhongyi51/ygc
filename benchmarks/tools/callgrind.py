#!/usr/bin/env python3
"""Collect deterministic instruction and simulated cache events, off the timing path."""
import argparse
import csv
import os
from pathlib import Path
import re
import subprocess

from reference import expected

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
parser = argparse.ArgumentParser()
parser.add_argument("--out", type=Path, default=Path("results/callgrind"))
parser.add_argument("--revisions", action="store_true",
                    help="compare the before/after binaries built with evolution.py")
parser.add_argument("--cases", nargs="+", default=["vm", "vm-borrow", "graph", "graph-hot"])
args = parser.parse_args()
out = args.out
out.mkdir(exist_ok=True, parents=True)
Path("tmp").mkdir(exist_ok=True)
writer = None
with (out / "events.csv").open("w") as csvfile:
    for name in args.cases:
        checksum = None
        engines = (["old", "new"] if name.startswith("vm")
                   else ["old", "new", "fast", "by-ref", "old-array", "new-array"])
        for engine in (["before", "after"] if args.revisions else engines):
            key = f"{name}.{engine}"
            raw = "tmp/callgrind." + key
            count = 65536 if name.startswith("vm") or name == "graph-shift" else 32768
            program = ("tmp/evolution/bin/" if args.revisions else "bin/") + engine
            command = ["valgrind", "--tool=callgrind", "--cache-sim=yes", "--branch-sim=yes",
                       "--I1=32768,8,64", "--D1=49152,12,64", "--LL=33554432,16,64",
                       "--callgrind-out-file=" + raw,
                       program, name, str(count), "512", "0", "auto"]
            print(key,flush=True)
            result = subprocess.run(command, capture_output=True, text=True, check=True)
            value = int(result.stdout.split()[1])
            if checksum is None:
                checksum = value
            assert checksum == value == expected(name, count)
            data = Path(raw).read_text()
            events = re.search(r"^events: (.+)$", data, re.M).group(1).split()
            # The annotation tool reports the global summary. Use that
            # exact line for revision comparisons. Preserve the original
            # historical study's per-function totals when reproducing it.
            field = "summary" if args.revisions else "totals"
            numbers = list(map(int, re.search(rf"^{field}: (.+)$", data, re.M).group(1).split()))
            assert len(events) == len(numbers)
            row = {"workload": name, "engine": engine, "iterations": count, "checksum": checksum,
                   **dict(zip(events, numbers))}
            if writer is None:
                writer = csv.DictWriter(csvfile, fieldnames=list(row), lineterminator="\n")
                writer.writeheader()
            writer.writerow(row)
            csvfile.flush()
            annotated = subprocess.check_output(["callgrind_annotate", "--auto=no",
                 "--show=Ir,Dr,Dw,D1mr,D1mw", "--threshold=95", raw], text=True)
            annotated = annotated.replace(str(ROOT) + "/", "").replace(str(ROOT.parent) + "/", "")
            annotated = re.sub(
                r"/[^ ]+/registry/src/[^/]+/gc-0.5.1/", "gc-0.5.1/", annotated)
            annotated = re.sub(r"tmp/evolution/tmp[a-z0-9_]+/", "", annotated)
            annotated = "\n".join(line.rstrip() for line in annotated.splitlines())
            (out / (key + ".txt")).write_text(annotated.rstrip() + "\n")
