#!/usr/bin/env python3
"""Aggregate whole processes. Paired uncertainty uses an exact bootstrap CDF."""

import argparse
import csv
import gzip
import json
import math
import random
import statistics
from collections import Counter, defaultdict
from functools import lru_cache
from pathlib import Path

from measure import PROFILES, SERIES, Job, jobs, verify

KEY = tuple(Job.__dataclass_fields__)
FIELDS = (
    "total_ms",
    "cpu_ms",
    "rss_mib",
    "batch_p99_us",
    "round_p99_us",
    "queue_p99_us",
    "deadline_p99_us",
    "drain_ms",
)
PCTS = (("p50", 500), ("p95", 950), ("p99", 990), ("p999", 999), ("max", 1000))


def quantiles(values):
    ordered = sorted(values)
    n = len(ordered)
    assert n > 0
    return {key: ordered[(n * p + 999) // 1000 - 1] / 1000 for key, p in PCTS}


def summarize(row):
    record = {k: v for k, v in row.items() if k != "samples"}
    for field in ("wall", "drain", "cpu", "active", "gc", "publish", "scan", "mark", "sweep"):
        if field + "_ns" in row:
            record[field + "_ms"] = row[field + "_ns"] / 1e6
    total = (row["wall_ns"] + row["drain_ns"]) / 1e6
    record.update(
        total_ms=total,
        mops=row["count"] / total / 1000,
        rss_mib=row["rss_kib"] / 1024,
        drain_pct=100 * record["drain_ms"] / total,
    )
    if "moves" in row:
        record["migration_pct"] = 100 * row["moves"] * row["batch_size"] / row["count"]
        record["avg_cores"] = record["cpu_ms"] / total
    if row.get("sent"):
        record["remote_pct"] = 100 * row["remote"] / row["sent"]
    if row.get("exchanges"):
        record["cross_lane_pct"] = 100 * row["cross_lane"] / row["exchanges"]
    if "pending_bytes" in row:
        if "max_slice_ns" in row:
            record["max_slice_us"] = row["max_slice_ns"] / 1000
        record["pending_mib"] = row["pending_bytes"] / (1 << 20)
        record["allocated_mib"] = row["reclaimed_bytes"] / (1 << 20)
        record["allocations_per_op"] = row["reclaimed"] / row["count"]
        if row["reclaimed"]:
            record["examined_per_alloc"] = row["examined"] / row["reclaimed"]
        phases = ("publish", "scan", "mark", "sweep")
        duration = sum(record[x + "_ns"] for x in phases)
        if duration:
            for key in phases:
                record[key + "_pct"] = 100 * record[key + "_ns"] / duration
    for name, samples in row["samples"].items():
        assert name in SERIES and samples
        record[name + "_n"] = len(samples)
        for key, value in quantiles(samples).items():
            record[f"{name}_{key}_us"] = value
        if name in ("round", "deadline", "queue", "batch"):
            record[f"{name}_gt1ms_pct"] = 100 * sum(x > 1_000_000 for x in samples) / len(samples)
        if name == "deadline" and row["suite"] == "service":
            record["deadline_gt10ms_pct"] = 100 * sum(x > 10_000_000 for x in samples) / len(samples)
    return record


def median(items):
    return statistics.median(items)


@lru_cache(None)
def ranks(n):
    """Quantile indices of the ordinary bootstrap of an odd-sized median.

    A resampled median is <= order statistic i iff a strict majority
    of draws fall in the first i ranks, a binomial survival probability.
    Compare exact integers to avoid rounding the 2.5% and 97.5% tails.
    """
    assert n > 0 and n % 2 == 1

    def at(p):
        for i in range(1, n + 1):
            num = sum(math.comb(n, k) * i**k * (n - i) ** (n - k) for k in range(n // 2 + 1, n + 1))
            if num * 40 >= p * n**n:
                return i - 1
        raise AssertionError

    return at(1), at(39)


def interval(samples):
    values = sorted(samples)
    n = len(values)
    if n % 2 == 1:
        low, high = ranks(n)
        return values[low], values[high]
    # Only for user-chosen even replication counts. The published study
    # uses 11 or 15. Reuse the same draws for each statistic of a group.
    rng = random.Random(981)
    draws = sorted(median(rng.choices(values, k=n)) for _ in range(4000))
    return draws[99], draws[3899]


def grouped(processes):
    groups = defaultdict(dict)
    for row in processes:
        key = tuple(row[k] for k in KEY)
        assert row["rep"] not in groups[key]
        groups[key][row["rep"]] = row
    return groups


def aggregate(groups):
    for key, process_map in sorted(groups.items()):
        records = list(process_map.values())
        assert len({p["checksum"] for p in records}) == 1
        out = dict(zip(KEY, key, strict=True))
        out.update(reps=len(records), cpus=records[0]["cpus"], checksum=records[0]["checksum"])
        fields = set().union(*records)
        for field in sorted(fields - set(KEY) - {"index", "rep", "seed", "cpus", "checksum", "quick"}):
            if field.endswith("_ns") or field.endswith("_bytes") or field == "rss_kib":
                continue
            values = [x[field] for x in records if field in x]
            if field == "scheduled_as":
                assert len(values) == len(records) and len(set(values)) == 1
                out[field] = values[0]
            elif field.endswith("_n"):
                out[field] = sum(values)
            elif len(values) == len(records):
                out[field] = median(values)
        out["min_total_ms"] = min(x["total_ms"] for x in records)
        out["max_total_ms"] = max(x["total_ms"] for x in records)
        out["throttled_runs"] = sum(x["throttled_us"] > 0 for x in records)
        out["min_queue_n"] = min(x.get("queue_n", 0) for x in records)
        out["max_rss_mib"] = max(x["rss_mib"] for x in records)
        yield out


def label(row):
    return f"{row['case']}/{row['mode']}/{row['workers']}/{row['engine']}/{row['limit_kib']}"


def comparisons(groups):
    # Explicit comparisons within one randomized block. Each complete
    # process is one observation, even if millions of values were timed.
    by_scenario = {
        (r["suite"], label(r)): rows for rows in groups.values() for r in [next(iter(rows.values()))]
    }
    assert len(by_scenario) == len(groups)
    for (suite, test), after in sorted(by_scenario.items()):
        row = next(iter(after.values()))
        refs = []

        def add(**changes):
            refs.append(label(dict(row, **changes)))

        for name in ("gc", "tls", "inline", "bg", "budget", "dual", "sliced", "paced-slice"):
            add(engine=name)
        if "scheduled_as" in row:
            for engine in ("broadcast", "gate-64", "bg-64", "broadcast-64"):
                add(engine=engine)
        if suite == "layout":
            add(engine="indexed-dual")
            add(engine="indexed-paced-slice")
        if row["mode"] == "multi":
            add(mode="local", workers=1, engine="tls")
            add(mode="local", workers=1)
        if suite == "isolation":
            add(mode="shards", engine="tls")
            add(mode="shards", engine="tls", workers=4)
        if suite == "scale":
            add(workers=1)
        if suite == "pressure":
            add(limit_kib=4096)
            add(engine="bg", limit_kib=4096)
        if row["case"] in ("graph-inline", "graph-hot-inline"):
            add(case=row["case"].removesuffix("-inline"))
        if row["case"] in ("hub-inline", "hub-frozen"):
            add(case="hub")
            add(case="hub-inline")
        if row["case"].endswith("-once"):
            add(case=row["case"].removesuffix("-once"))
        if row["case"] == "vm-borrow":
            add(case="vm")
        for name in sorted(set(refs)):
            if test == name or (suite, name) not in by_scenario:
                continue
            before = by_scenario[(suite, name)]
            assert before.keys() == after.keys()
            output = dict(suite=suite, reference=name, test=test, n=len(after))
            fields = FIELDS
            if "scheduled_as" in row:
                fields += ("pace_requests", "resume_p99_us", "deadline_gt10ms_pct")
            if suite in ("large", "layout"):
                fields += ("round_p999_us", "round_max_us", "with_setup_ms", "wall_ms")
            for field in fields:
                if not all(field in after[i] and before[i].get(field, 0) > 0 for i in after):
                    continue
                # For different workloads, normalize throughput and CPU
                # but retain absolute latency per equally sized batch.
                values = [
                    after[i][field]
                    / before[i][field]
                    * (before[i]["count"] / after[i]["count"] if field in ("total_ms", "cpu_ms") else 1)
                    for i in sorted(after)
                ]
                low, high = interval(values)
                output[field + "_ratio"] = median(values)
                output[field + "_lo"] = low
                output[field + "_hi"] = high
            yield output


def write_table(path, rows):
    rows = list(rows)
    fields = dict.fromkeys(k for row in rows for k in row)
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, fields, lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: round(v, 7) if isinstance(v, float) else v for k, v in row.items()})


def read_gz(path):
    with gzip.open(path, "rt") as data:
        for line in data:
            yield json.loads(line)


def process_raw(folder, suites, check):
    for suite in suites:
        path = folder / f"{suite}.jsonl.gz"
        print(f"verify {suite}", flush=True)
        for record in read_gz(path):
            assert record["suite"] == suite
            verify(record, check)
            yield summarize(record)


def check_groups(group_map, published):
    schedules = defaultdict(Counter)
    for key, sample in group_map.items():
        assert set(sample) == set(range(len(sample)))
        job = Job(*key)
        schedules[job.suite][job] = len(sample)
        assert len({(r["cpus"], r["seed"], r["quick"]) for r in sample.values()}) == 1
        if published:
            assert not any(x["quick"] for x in sample.values())
            assert len(sample) == (
                11 if job.suite in {"one", "scale", "pressure", "isolation", "service"} else 15
            )
    if published:
        assert set(schedules) == set(PROFILES)
        for suite, found in schedules.items():
            assert set(found) == set(jobs(suite))
            for i in range(next(iter(found.values()))):
                records = [v[i] for k, v in group_map.items() if k[0] == suite]
                assert {r["index"] for r in records} == set(range(len(found)))
    assert group_map


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("folder", type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--from-processes", action="store_true")
    parser.add_argument("--suites", choices=PROFILES, nargs="+", default=PROFILES)
    parser.add_argument("--published", action="store_true")
    args = parser.parse_args()
    assert __debug__, "verification requires Python assertions"
    args.out.mkdir(parents=True, exist_ok=True)
    if args.from_processes:
        processes = list(read_gz(args.folder / "processes.jsonl.gz"))
    else:
        processes = list(process_raw(args.folder, args.suites, True))
        with gzip.open(args.out / "processes.jsonl.gz", "wt", compresslevel=7) as f:
            for record in processes:
                f.write(json.dumps(record, separators=(",", ":")) + "\n")
    group_map = grouped(processes)
    check_groups(group_map, args.published)
    write_table(args.out / "summary.csv", aggregate(group_map))
    write_table(args.out / "paired.csv", comparisons(group_map))
    print(f"{len(group_map)} groups | {len(processes)} fresh processes")


if __name__ == "__main__":
    main()
