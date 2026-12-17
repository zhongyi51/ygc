#!/usr/bin/env python3
"""Validate all raw results against an independent integer model and summarize."""
from collections import defaultdict
import argparse
import csv
import gzip
import json
import math
from pathlib import Path
import random
from statistics import median

from reference import expected
from run import schedule


def quantile(values, fraction):
    if not values:
        return None
    return sorted(values)[max(0, math.ceil(len(values) * fraction) - 1)]


def write_csv(path, rows):
    columns = dict.fromkeys(key for row in rows for key in row)
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=columns, lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: round(v, 5) if isinstance(v, float) else v for k, v in row.items()})


def stats(rows):
    times = [r["ns"] / 1e6 for r in rows]
    first = rows[0]
    result = dict(operations=first["count"], checksum=first["checksum"], runs=len(rows),
                  median_ms=median(times), min_ms=min(times), max_ms=max(times),
                  million_ops_s=first["count"] / median(times) / 1000,
                  drain_ms=median(r["drain_ns"] for r in rows) / 1e6,
                  including_drain_ms=median(r["ns"] + r["drain_ns"] for r in rows) / 1e6,
                  rss_mib=median(r["peak_rss_kib"] for r in rows) / 1024,
                  reported_cycles=median(r["cycles"] for r in rows),
                  reported_heap_bytes=median(r["heap_bytes"] for r in rows))
    for label, fraction in (("p50", .5), ("p95", .95), ("p99", .99), ("max", 1)):
        result["batch_" + label + "_us"] = median(
            quantile(r["batch_ns"], fraction) for r in rows) / 1e3
    if first["suite"] in ("probes", "controlled"):
        # Aggregate pause distributions within one engine and workload.
        # Maxima per run and total pause times use the median across runs.
        pauses = [v for r in rows for v in r["pause_ns"]]
        result.update(pause_samples=len(pauses),
                      pause_total_ms=median(sum(r["pause_ns"]) for r in rows) / 1e6,
                      median_longest_us=median(max(r["pause_ns"], default=0) for r in rows) / 1e3)
        if pauses:
            for label, fraction in (("p50", .5), ("p95", .95), ("p99", .99), ("max", 1)):
                result["pause_" + label + "_us"] = quantile(pauses, fraction) / 1e3
        if "metrics" in first:
            for key in first["metrics"]:
                result[key] = median(r["metrics"][key] for r in rows)
            major = [v for r in rows for v, full in zip(r["pause_ns"], r["full"]) if full]
            if major:
                result["finishing_major_p50_us"] = median(major) / 1e3
        if "go" in first:
            for key in first["go"]:
                result["go_" + key] = median(r["go"][key] for r in rows)
    return result


def paired(pairs):
    rng = random.Random(1009)

    def ratio(items):
        return median(t[0] for t in items) / median(t[1] for t in items)

    resampled = [ratio(rng.choices(pairs, k=len(pairs))) for _ in range(10000)]
    return dict(speedup=ratio(pairs), median_pair_ratio=median(a / b for a, b in pairs),
                low=quantile(resampled, .025),
                high=quantile(resampled, .975), wins=sum(a > b for a, b in pairs))


def analyze(folder, suite, complete):
    grouped = defaultdict(list)
    with gzip.open(folder / (suite + ".jsonl.gz"), "rt") as handle:
        for line in handle:
            r = json.loads(line)
            key = (r["engine"], r["case"], r["policy"], r["threshold"])
            assert r["suite"] == suite and r["ns"] > 0 and r["peak_rss_kib"] > 0
            assert r["count"] == r["batch_size"] * len(r["batch_ns"])
            assert sum(r["batch_ns"]) <= r["ns"]
            assert r["checksum"] == expected(r["case"], r["count"]), key
            if r.get("metrics"):
                m = r["metrics"]
                assert m["minor"] + m["major"] == r["cycles"]
                assert m["incremental"] <= m["major"]
                assert sum(r["full"]) == m["major"]
                assert all(v >= 0 for v in m.values())
            if r["engine"] == "go" and suite == "probes":
                assert r["cycles"] <= 256 and sum(r["pause_ns"]) == r["go"]["pause_ns"]
            if r["engine"] == "g1" and suite == "probes":
                assert len(r["pause_ns"]) == r["cycles"]
            grouped[key].append(r)
    assert grouped
    if complete:
        assert set(grouped) == set(schedule(suite))
        assert len(set(len(group) for group in grouped.values())) == 1
    output = []
    for (engine, case, policy, threshold), runs in sorted(grouped.items(), key=lambda e: e[0][1:]+e[0][:1]):
        assert [r["sample"] for r in runs] == list(range(len(runs)))
        output.append(dict(case=case, engine=engine, mode=policy, threshold=threshold, **stats(runs)))
    write_csv(folder / (suite + ".csv"), output)
    if suite in ("auto", "borrowed"):
        ratios = []
        for (engine, case, mode, threshold), runs in sorted(grouped.items()):
            versus = ("optional" if engine == "optional-ref" else "new") if suite == "borrowed" else "old"
            if engine == versus:
                continue
            base = grouped.get((versus, case, mode, threshold))
            if not base:
                continue
            pairs = [(old["ns"], new["ns"]) for old, new in zip(base, runs, strict=True)]
            ratios.append(dict(case=case, engine=engine, versus=versus, runs=len(runs), **paired(pairs)))
        if ratios:
            write_csv(folder / ("speedups.csv" if suite == "auto" else "borrowed-speedups.csv"), ratios)
    print(suite, sum(map(len, grouped.values())), "runs validated against reference")


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--folder", type=Path, default=Path("results"))
    p.add_argument("--suites", nargs="+", default=["auto", "probes", "controlled", "threshold", "borrowed"])
    p.add_argument("--subset", action="store_true")
    options = p.parse_args()
    for name in options.suites:
        analyze(options.folder, name, not options.subset)
