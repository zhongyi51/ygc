#!/usr/bin/env python3
"""Verify the bundled process tables and window checks without compiling any code."""

import argparse
import csv
import statistics
import tempfile
from collections import Counter
from pathlib import Path

import arrivals
import large
import replicate
import retention
import steady
from analyze import KEY, aggregate, check_groups, comparisons, grouped, read_gz, write_table
from measure import Job
from oracle import allocations, expected, family


def check_table(path, rows):
    with tempfile.TemporaryDirectory() as folder:
        rebuilt = Path(folder) / path.name
        write_table(rebuilt, rows)
        assert path.read_bytes() == rebuilt.read_bytes(), path


def phase_totals(groups):
    fields = ("publish", "scan", "mark", "sweep")
    for key, rows in sorted(groups.items()):
        if "gc_ns" in rows[0]:
            sums = {k: sum(r[k + "_ns"] for r in rows.values()) for k in fields}
            result = dict(zip(KEY, key, strict=True))
            result.update(reps=len(rows), phase_ns=sum(sums.values()))
            if result["phase_ns"]:
                for name, ns in sums.items():
                    result[name + "_pct"] = 100 * ns / result["phase_ns"]
                yield result


def process_tables(base, study, deep):
    folder = base / study
    rows = list(read_gz(folder / "processes.jsonl.gz"))
    series = []
    paired = []
    expected_groups = {
        "": 393,
        "repeat": 69,
        "large": 14,
        "layout": 10,
        "arrivals": 84,
        "flow": 78,
        "current": 150,
    }
    rates = (
        arrivals.FLOW_RATES if study == "flow" else arrivals.RATES if study == "arrivals" else (None,)
    )
    n = 0
    for rate in rates:
        groups = grouped(x for x in rows if x.get("offer_rps") == rate)
        n += len(groups)
        check_groups(groups, not study)
        if study:
            assert all(len(r) == 11 for r in groups.values())
        if study in ("repeat", "current"):
            suites = replicate.CURRENT if study == "current" else replicate.CASES
            assert {Job(*key) for key in groups} == {
                job for s in suites for job in replicate.schedule(s)
            }
        if rate:
            assert {Job(*key) for key in groups} == set(arrivals.schedule(study == "flow"))
            series.extend({k: r.get(k) for k in arrivals.KEYS} for r in aggregate(groups))
            paired.extend(dict(offer_rps=rate, **p) for p in comparisons(groups))
        else:
            series.extend(aggregate(groups))
            paired.extend(comparisons(groups))
    assert n == expected_groups[study] and len(rows) == sum(r["reps"] for r in series)
    for row in rows:
        assert not row["quick"]
        assert row["batch_n"] * row["batch_size"] == row["count"]
        assert row["total_ms"] == (row["wall_ns"] + row["drain_ns"]) / 1e6
        if study in ("large", "layout"):
            assert row["reclaimed"] == large.allocations(row)
            if deep:
                assert row["checksum"] == large.oracle(row["anchors"], row["count"])
        else:
            args = row["case"], row["count"], row["tasks"], row["mode"] == "sync"
            if "reclaimed" in row:
                assert row["reclaimed"] == allocations(*args)
            if deep:
                assert row["checksum"] == expected(family(args[0]), *args[1:])
    check_table(folder / "summary.csv", series)
    check_table(folder / "paired.csv", paired)
    if not study:
        check_table(folder / "phases.csv", phase_totals(groups))
    if study in ("repeat", "current"):
        check_table(folder / "comparison.csv", replicate.compare(base, paired))
    with (folder / "tails.csv").open() as f:
        for r in csv.DictReader(f):
            shares = sum(float(v) for k, v in r.items() if k.endswith("_pct") and v)
            assert abs(shares - 100) < 1e-5
            assert int(r["tail_n"]) >= int(r["reps"]) * int(r["min_tail_n"]) > 0
    reclaimed = sum(r["reclaimed"] for r in rows if "gc_ns" in r or study in ("large", "layout"))
    print(study or "primary", n, "groups", len(rows), "processes", reclaimed, "shared records")
    return len(rows)


def check_windows(path):
    with (path / "summary.csv").open() as f:
        rows = list(csv.DictReader(f))
    assert len(rows) == 12
    assert {(r["case"], r["engine"]) for r in rows} == {
        (c, e) for c in steady.COUNTS for e in ("paced-slice", "budget", "dual")
    }
    total = 0
    for result in rows:
        case, engine = result["case"], result["engine"]
        windows = int(result["windows"])
        assert windows == 128 and int(result["ops_per_window"]) == steady.COUNTS[case]
        with (path / f"{engine}-{case}.csv").open() as f:
            values = [{k: int(v) for k, v in r.items()} for r in csv.DictReader(f)]
        end = values.pop()
        assert len(values) == windows and end["drained"] == 1
        assert all(r["window"] == i and not r["drained"] for i, r in enumerate(values, 1))
        for row in [*values, end]:
            assert row["allocated"] == row["reclaimed"] + row["live"]
            assert row["checksum"] == int(result["checksum"])
        assert end["live"] == end["pending_bytes"] == int(result["remaining"]) == 0
        table = 16386 if case.startswith("hub") else 0
        count = allocations(case, steady.COUNTS[case], steady.TASKS, False)
        assert end["allocated"] == table + (count - table + steady.TASKS) * windows
        assert end["allocated"] == int(result["records"]) == int(result["reclaimed"])
        assert end["token_drops"] == int(result["token_drops"]) == windows * steady.TASKS
        total += end["allocated"]
    print("steady", len(rows), "processes", total, "reclaimed")


def check_retention(path):
    with (path / "observations.csv").open() as f:
        rows = list(csv.DictReader(f))
    with (path / "summary.csv").open() as f:
        summaries = list(csv.DictReader(f))
    engines = set(retention.ENGINES)
    assert {r["engine"] for r in summaries} == engines and len(summaries) == len(engines)
    assert len(rows) == 5 * len(engines)
    assert {(int(r["rep"]), int(r["index"])) for r in rows} == {
        (rep, i) for rep in range(5) for i in range(len(engines))
    }
    case = retention.CASE
    count = steady.COUNTS[case]
    records = (allocations(case, count, steady.TASKS, False) + steady.TASKS) * 128
    for r in rows:
        assert r["case"] == case and int(r["windows"]) == 128 and int(r["seed"]) == 49334
        assert int(r["records"]) == records and int(r["remaining"]) == 0
        assert int(r["trim_success"]) in (0, 1) and float(r["trim_ms"]) > 0
        delta = float(r["before_rss_mib"]) - float(r["after_rss_mib"])
        assert abs(float(r["released_mib"]) - delta) < 2e-7
    for result in summaries:
        subset = [r for r in rows if r["engine"] == result["engine"]]
        assert len(subset) == int(result["reps"]) == 5
        assert {int(r["rep"]) for r in subset} == set(range(5))
        assert int(result["trim_successes"]) == sum(int(r["trim_success"]) for r in subset)
        for field in result:
            if field.endswith(("_mib", "_ms")):
                assert float(result[field]) == statistics.median(float(r[field]) for r in subset)
    print("retention", len(rows), "processes", len(rows) * records, "reclaimed")


def check_profiles(path):
    with (path / "threads.csv").open() as f:
        roles = {(r["case"], r["role"]): int(r["samples"]) for r in csv.DictReader(f)}
    counts = Counter()
    with (path / "hotspots.csv").open() as f:
        for row in csv.DictReader(f):
            counts[row["case"], row["role"]] += int(row["samples"])
    assert len(roles) == 27 and Counter(roles) == counts
    with (path / "memcheck.csv").open() as f:
        rows = list(csv.DictReader(f))
    assert len(rows) == 6 and all(r["definitely_lost"] == r["indirectly_lost"] == "0" for r in rows)
    print("profile", sum(roles.values()), "samples")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("folder", type=Path, nargs="?", default=Path("results"))
    p.add_argument("--deep", action="store_true", help="replay the independent arithmetic models")
    p.add_argument("--phases", type=Path, help="only write aggregated phase costs to this path")
    args = p.parse_args()
    assert __debug__, "requires Python assertions"
    if args.phases:
        groups = grouped(read_gz(args.folder / "processes.jsonl.gz"))
        write_table(args.phases, phase_totals(groups))
        return
    assert (
        sum(
            process_tables(args.folder, s, args.deep)
            for s in ("", "repeat", "large", "layout", "arrivals", "flow", "current")
        )
        == 9602
    )
    check_windows(args.folder / "steady")
    check_retention(args.folder / "retention")
    check_profiles(args.folder / "profile")


if __name__ == "__main__":
    main()
