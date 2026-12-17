#!/usr/bin/env python3
"""Build a self-contained, network-free study companion from per-process results."""

import argparse
import json
from pathlib import Path

from analyze import KEY, aggregate, grouped, ranks, read_gz

METRICS = [
    "round_p99_us",
    "queue_p99_us",
    "deadline_p99_us",
    "batch_p99_us",
    "total_ms",
    "drain_ms",
    "cpu_ms",
    "rss_mib",
]
COLUMNS = [
    "reps",
    "cpus",
    "batch_n",
    "queue_n",
    "min_queue_n",
    "mops",
    "migration_pct",
    "remote_pct",
    "cross_lane_pct",
    "pending_mib",
    "allocated_mib",
    "busy",
    "invalidated",
    "finalized",
    "reclaimed",
    "old_only",
    "majors",
    "cycles",
    "checksum",
    "pace_requests",
    "force_p50_us",
    "round_gt1ms_pct",
    "max_rss_mib",
]
LATENCY = ["batch", "resume", "round", "queue", "driver", "deadline"]
COLUMNS.extend(f"{key}_{q}_us" for key in LATENCY for q in ("p50", "p95", "p99", "p999"))


def payload(folder):
    groups = grouped(read_gz(folder / "processes.jsonl.gz"))
    rows = []
    for row in aggregate(groups):
        ident = tuple(row[k] for k in KEY)
        group = groups[ident]
        processes = [group[i] for i in range(len(group))]
        info = {k: row[k] for k in set(KEY).union(COLUMNS) if k in row}
        info = {k: round(v, 6) if isinstance(v, float) else v for k, v in sorted(info.items())}
        info["samples"] = {
            field: [round(x[field], 6) for x in processes] for field in METRICS if field in row
        }
        info["ranks"] = ranks(len(group))
        if "gc_ms" in row:
            info["phases"] = [
                sum(x[col + "_ns"] for x in processes) for col in ["publish", "scan", "mark", "sweep"]
            ]
        rows.append(info)
    return rows


def main():
    p = argparse.ArgumentParser()
    p.add_argument("data", type=Path, help="directory containing processes.jsonl.gz")
    p.add_argument("output", type=Path)
    args = p.parse_args()
    rows = payload(args.data)
    template = Path(__file__).with_name("study.html.in").read_text()
    raw = json.dumps(rows, separators=(",", ":"), ensure_ascii=False, allow_nan=False)
    html = template.replace("@@MEASUREMENTS@@", raw.replace("<", r"\u003c"))
    args.output.parent.mkdir(exist_ok=True, parents=True)
    args.output.write_text(html)
    print(f"{len(rows)} groups, {len(html.encode())} bytes")


if __name__ == "__main__":
    main()
