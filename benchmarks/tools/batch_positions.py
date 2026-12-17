"""Relate recurring slow application batches to separately timed GC work.

Only the deterministic, owner-only runs have comparable positions. Never
infer an individual application's pause by subtracting two measurements.
"""
import argparse
from collections import defaultdict
import gzip
import json
from pathlib import Path
from statistics import median

from evolution import FIELDS, ROOT, write

TIMES = ("ns", "mark_ns", "old_ns", "dirty_ns", "finalize_ns", "sweep_ns")
COUNTS = ("minor", "major", "marks", "sweeps", "bulk", "remembered", "reclaimed")
WORK = tuple(i for i, name in enumerate(FIELDS) if name != "ns" and not name.endswith("_ns"))


def inspect(key, apps, probes):
    assert len({(r["cycles"], r["live"], len(r["batch_ns"])) for r in apps + probes}) == 1
    n = len(apps[0]["batch_ns"])
    k = (n + 99) // 100

    def rank(values):
        # Break exact ties by batch order. A zero-GC batch is never a GC peak.
        return sorted((i for i, t in enumerate(values) if t), key=lambda i: -values[i])[:k]

    def positions(rows):
        return list(map(median, zip(*(r["batch_ns"] for r in rows), strict=True)))

    application = positions(apps)
    selected = rank(application)
    assert len(selected) == k
    by_seed = defaultdict(list)
    for r in apps:
        by_seed[r["seed"]].append(r)
    assert len(by_seed) == 2
    a, b = (set(rank(positions(rows))) for rows in by_seed.values())
    # Validate the entire trace, including setup and batches outside the tail.
    reference = probes[0]["events"]
    times = []
    counts = {}
    chosen = set(selected)
    for r in probes:
        totals = [0] * n
        phases = {i: dict.fromkeys(TIMES, 0) for i in selected}
        for entry, original in zip(r["events"], reference, strict=True):
            assert all(entry[j] == original[j] for j in WORK)
            i = entry[0] - 1
            assert -1 <= i < n
            if i == -1:
                continue
            totals[i] += entry[1]
            if i in chosen:
                for name in TIMES:
                    phases[i][name] += entry[FIELDS.index(name)]
        times.append((totals, phases))
    for i in selected:
        entries = [e for e in reference if e[0] == i + 1]
        counts[i] = dict(entries=len(entries), **{
            name: sum(e[FIELDS.index(name)] for e in entries) for name in COUNTS})
    gc = list(map(median, zip(*(t for t, _ in times), strict=True)))
    peaks = set(rank(gc))
    rows = []
    for order, i in enumerate(selected, 1):
        us = {name.replace("_ns", "_us"): median(v[i][name] for _, v in times) / 1000
              for name in TIMES[1:]}
        rows.append(dict(**key, rank=order, batch=i+1, app_us=application[i]/1000,
                         gc_us=gc[i]/1000, gc_peak=int(i in peaks), **us, **counts[i]))
    shares = {}
    for name in TIMES[1:]:
        ratios = []
        for _, phases in times:
            total = sum(v["ns"] for v in phases.values())
            if total:
                ratios.append(100 * sum(v[name] for v in phases.values()) / total)
        shares[name.replace("_ns", "_pct")] = round(median(ratios), 2) if ratios else None
    summary = dict(**key, apps=len(apps), probes=len(probes), batches=n, selected=k,
                   repeat=len(a & b), gc_peaks=len(peaks), overlap=len(chosen & peaks),
                   with_gc=sum(bool(counts[i]["entries"]) for i in selected), **shares)
    return summary, rows


def build(base, output):
    groups = defaultdict(list)
    for source in ("main", "replication"):
        with gzip.open(base / source / "runs.jsonl.gz", "rt") as f:
            for line in f:
                r = json.loads(line)
                assert r["engine"] in ("before", "after")
                groups[r["case"], r["engine"], r["probe"]].append(r)
    summary, details = [], []
    for case, engine, probe in sorted(groups):
        if not probe:
            report, rows = inspect(dict(case=case, engine=engine),
                                   groups[case, engine, False], groups[case, engine, True])
            summary.append(report)
            details.extend(rows)
    assert len(groups) == 2 * len(summary)
    output.mkdir(parents=True, exist_ok=True)
    write(output / "summary.csv", summary)
    write(output / "positions.csv", details)
    print("Matched", len(details), "recurring batch positions across", len(summary), "groups.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, default=ROOT / "results/evolution")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Python assertions are required.")
    build(args.base, args.base / "batches")
