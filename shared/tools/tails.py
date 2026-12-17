#!/usr/bin/env python3
"""Decompose the slowest 1% using aligned samples from each process.

Use the exact same observations as the timing run, without adding probes to
it. Only components of the same round or same response may be added. The
separate monitor stream has no per-request alignment to business work.
"""

import argparse
from collections import defaultdict
from pathlib import Path
from statistics import median

from analyze import KEY, read_gz, write_table


def slowest(samples, field, parts):
    totals = samples[field]
    count = (len(totals) + 99) // 100
    assert count and all(len(samples[p]) == len(totals) for p in parts)
    # Keep stable input order for exact ties at the percentile boundary.
    selected = sorted(range(len(totals)), key=totals.__getitem__, reverse=True)[:count]
    sums = {k: sum(samples[k][j] for j in selected) for k in parts}
    cost = sum(totals[j] for j in selected)
    assert sum(sums.values()) == cost
    assert all(sum(samples[k][j] for k in parts) == totals[j] for j in selected)
    return dict(n=count, total=cost, limit=totals[selected[-1]], **sums)


def breakdown(row):
    s = row["samples"]
    if row["suite"] == "service":
        yield "response", slowest(s, "deadline", ("driver", "queue", "batch", "resume"))
        return
    if "round" in s:
        if "resume" not in s:
            assert row["suite"] in ("large", "layout")
            s["resume"] = [r - b for r, b in zip(s["round"], s["batch"], strict=True)]
            assert all(x >= 0 for x in s["resume"])
        yield "round", slowest(s, "round", ("batch", "resume"))
    if "deadline" in s:
        yield "probe", slowest(s, "deadline", ("driver", "queue"))


IDENT = (*KEY, "offer_rps", "trace")


def aggregate(group):
    for ident, records in sorted(group.items()):
        items = list(records.values())
        assert set(records) == set(range(len(items)))
        total = sum(r["total"] for r in items)
        assert total > 0
        out = dict(zip(IDENT, ident, strict=True))
        out.update(
            reps=len(items),
            tail_n=sum(r["n"] for r in items),
            min_tail_n=min(r["n"] for r in items),
            median_tail_mean_us=median(r["total"] / r["n"] for r in items) / 1000,
            median_tail_cutoff_us=median(r["limit"] for r in items) / 1000,
        )
        # For each process the components sum exactly to that process's tail
        # time. Sum durations before dividing; these four shares add to 100%.
        for name in ("driver", "queue", "batch", "resume"):
            if name in items[0]:
                out[name + "_pct"] = 100 * sum(r[name] for r in items) / total
                out[name + "_median_us"] = median(r[name] / r["n"] for r in items) / 1000
        yield out


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("folder", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--suites", nargs="+", default=["tokio", "share", "service", "isolation", "scale", "pressure"]
    )
    args = parser.parse_args()
    assert __debug__
    grouped = defaultdict(dict)
    for suite in args.suites:
        for record in read_gz(args.folder / f"{suite}.jsonl.gz"):
            assert not record["quick"]
            for trace, data in breakdown(record):
                key = (*(record[k] for k in KEY), record.get("offer_rps"), trace)
                assert record["rep"] not in grouped[key]
                grouped[key][record["rep"]] = data
        print(suite, len(grouped), flush=True)
    assert grouped
    args.out.parent.mkdir(exist_ok=True, parents=True)
    write_table(args.out, aggregate(grouped))


if __name__ == "__main__":
    main()
