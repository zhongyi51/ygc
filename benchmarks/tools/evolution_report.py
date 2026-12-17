#!/usr/bin/env python3
"""Build the independent offline report from paired summaries and pause counters."""
import argparse
import csv
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def number(v):
    if not v:
        return None
    try:
        return float(v) if "." in v else int(v)
    except ValueError:
        return v


def read(path):
    with path.open() as f:
        return [{k: number(v) for k, v in r.items()} for r in csv.DictReader(f)]


def load(folder):
    comparisons = read(folder / "contrasts.csv")
    source = {}
    for filename in ("app", "pauses"):
        for r in read(folder / (filename + ".csv")):
            source[r["case"], r["engine"], filename] = r
    for r in comparisons:
        filename = "pauses" if r["metric"].startswith("gc_") else "app"
        for engine, key in (("reference", "base"), ("candidate", "trial")):
            original = source[r["case"], r[engine], filename]
            assert original["runs"] == r["runs"]
            assert original[r["metric"]] == r[key], (r, original)
    data = dict(contrasts=comparisons, pauses=read(folder / "pauses.csv"),
                stages=read(folder / "stages.csv"))
    for r in data["pauses"]:
        stages = [s for s in data["stages"] if s["case"] == r["case"] and s["engine"] == r["engine"]]
        assert sum(s["n"] for s in stages) == r["events"]
    return data


def build(base, output):
    data = {key: load(base / name) for key, name in (
        ("main", "."), ("worker", "worker"), ("single", "one-cpu"), ("policy", "policy"))}
    text = (ROOT / "tools/evolution.html.in").read_text()
    assert text.count("@DATA@") == 1
    values = json.dumps(data, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    output.write_text(text.replace("@DATA@", values.replace("<", r"\u003c")))
    print("Verified", sum(len(d["contrasts"]) for d in data.values()), "paired estimates")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, default=ROOT / "results/evolution")
    parser.add_argument("--out", type=Path, default=ROOT.parent / "docs/evolution.html")
    args = parser.parse_args()
    build(args.base, args.out)
