#!/usr/bin/env python3
"""Build the offline performance explorer from verified CSVs."""
import argparse
import csv
import json
import os
from pathlib import Path

from reference import expected

TOOLS = Path(__file__).resolve().parent
os.chdir(TOOLS.parent)
p = argparse.ArgumentParser()
p.add_argument("--folder", type=Path, default=Path("results"))
p.add_argument("--out", type=Path, default=Path("../docs/profiling.html"))
options = p.parse_args()


def value(field):
    if not field:
        return None
    try:
        return float(field) if "." in field else int(field)
    except ValueError:
        return field


def load(name):
    with (options.folder / (name + ".csv")).open(newline="") as f:
        return [{k: value(v) for k, v in row.items() if v} for row in csv.DictReader(f)]


data = {key: load(key) for key in ["auto", "speedups", "controlled", "probes", "threshold", "borrowed", "degree"]}
data["events"] = load("callgrind/events")
for r in data["events"]:
    assert r["checksum"] == expected(r["workload"], r["iterations"])
if (options.folder / "replication/auto.csv").exists():
    data["repeat"] = load("replication/auto")
    data["repeatSpeed"] = load("replication/speedups")
data["version"] = (options.folder / "environment.txt").read_text().splitlines()[0].removeprefix("Source commit ")[:12]
template = (TOOLS / "report.html.in").read_text()
assert template.count("__YGC_DATA__") == 1
payload = json.dumps(data, ensure_ascii=True, separators=(",", ":"), allow_nan=False).replace("<", r"\u003c")
options.out.parent.mkdir(parents=True, exist_ok=True)
options.out.write_text(template.replace("__YGC_DATA__", payload), encoding="utf-8")
print("Wrote", options.out, options.out.stat().st_size, "bytes")
