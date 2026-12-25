#!/usr/bin/env python3
"""Audit measured source trees and ancillary tables without running timings."""
import argparse
import csv
from collections import Counter
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

from build import HERE, ROOT, STOCK, digest, execute
from overlay import apply
from profile_cpu import CASES, PERIODS_US, SHORT_US, VARIANTS


def json_file(path):
    return json.loads(path.read_text())


def sources(variant, record):
    # Rebuild all input hashes independently of the binary cache. This also
    # checks that the overlays still match the pinned historical sources.
    with tempfile.TemporaryDirectory() as export:
        tree = Path(export)
        rev = record["revision"]
        assert len(rev) == 40 and all(c in "0123456789abcdef" for c in rev)
        archive = execute(["git", "archive", rev, "Cargo.toml", "Cargo.lock", "src",
                           "local", "shared", "benches", "examples", "README.md"],
                          stdout=subprocess.PIPE).stdout
        execute(["tar", "-xf", "-"], cwd=tree, input=archive)
        apply(tree, variant)
        if variant in STOCK:
            lab = tree / "shared/lab/examples"
            lab.mkdir(exist_ok=True)
            shutil.copyfile(HERE / "sharing.rs", lab / "sharing.rs")
        h = hashlib.sha256()
        for path in sorted(tree.rglob("*")):
            if path.is_file() and (path.name in ("Cargo.toml", "Cargo.lock") or path.suffix == ".rs"):
                h.update(path.relative_to(tree).as_posix().encode() + b"\0")
                h.update(hashlib.sha256(path.read_bytes()).digest())
        assert h.hexdigest() == record["rust_inputs"], f"{variant} inputs differ"


def audit_sources(out):
    base = json_file(out / "settings.json")["build"]
    assert digest(HERE / "build.py") == base["builder"]
    assert digest(ROOT / "shared/tools/pc.c") == base["pc"]
    variants = base["variants"].copy()
    for key, item in json_file(out / "isolate.json").items():
        if key in variants:
            assert item == variants[key]
        else:
            variants["isolate-" + key] = item
    for key, item in json_file(out / "packing.json")["variants"].items():
        if key == "core":
            assert item == variants[key]
        else:
            variants["pack-" + key] = item
    for key in ("arrivals", "counters"):
        variants[key] = json_file(out / f"{key}.json")
    hashes = [v for item in variants.values() for v in item["binaries"].values()]
    assert len(set(hashes)) == len(hashes)
    for key, item in variants.items():
        sources(key, item)
    print(f"Verified source hashes of {len(variants)} isolated builds")


def rows(path):
    with path.open() as f:
        yield from csv.DictReader(f)


def audit_profiles(folder, periods):
    assert json_file(folder / "cpu-periods.json") == list(periods)
    want = {(v, c, r) for v in VARIANTS for c in CASES for r in ("main", "collector", "worker")}

    def key(r):
        return r["variant"], r["scenario"], r["role"]

    totals = {}
    for r in rows(folder / "cpu-threads.csv"):
        want.remove(key(r))
        assert int(r["missed"]) >= 0 and int(r["samples"]) >= 0 and float(r["cpu_ms"]) >= 0
        totals[key(r)] = int(r["samples"])
    assert not want
    counts = Counter()
    seen = set()
    for r in rows(folder / "cpu-profile.csv"):
        k, n = key(r), int(r["samples"])
        assert (k, r["category"]) not in seen and n > 0
        seen.add((k, r["category"]))
        assert r["pct"] == f"{100*n/totals[k]:.3f}"
        counts[k] += n
    assert all(counts[k] == v for k, v in totals.items())


def audit_cooperation(out):
    want = {(r, m, n) for r in ("multi", "local") for m in ("parking", "await", "fast-await")
            for n in (128, 4096)}
    for row in rows(out / "cooperation.csv"):
        n = int(row["pairs"])
        want.remove((row["runtime"], row["method"], n))
        assert int(row["tasks"]) == 32
        polls = n // 64 if row["method"] == "await" else 1
        assert int(row["min_polls"]) == polls == int(row["max_polls"])
        assert int(row["min_first_pairs"]) == n // polls == int(row["max_first_pairs"])
    assert not want


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", type=Path, default=ROOT / "docs/ownership-results")
    args = ap.parse_args()
    assert __debug__
    audit_sources(args.out)
    audit_cooperation(args.out)
    audit_profiles(args.out, PERIODS_US)
    audit_profiles(args.out / "short", SHORT_US)
    print("Verified CPU profile totals and cooperation controls")
