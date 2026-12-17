#!/usr/bin/env python3
"""Callgrind instruction and cache simulation, or independent native Memcheck runs."""

import argparse
import os
import re
import subprocess
from collections import Counter
from pathlib import Path

from analyze import write_table
from measure import BIN, ROOT
from oracle import expected, family

CASES = (
    "vm",
    "vm-borrow",
    "vm-once",
    "vm-borrow-once",
    "graph",
    "graph-hot",
    "graph-hot-inline",
    "hub",
    "hub-inline",
    "hub-frozen",
)
FLAGS = [
    "--tool=callgrind",
    "--cache-sim=yes",
    "--branch-sim=yes",
    "--I1=32768,8,64",
    "--D1=49152,12,64",
    "--LL=33554432,16,64",
]
MEMCHECK = [
    "--tool=memcheck",
    "--leak-check=full",
    "--show-leak-kinds=definite,indirect,possible",
    "--errors-for-leak-kinds=definite,indirect",
    "--track-origins=yes",
    "--error-exitcode=71",
]


def summarize(callgrind, name, engine, steps):
    totals = {}
    for line in callgrind.read_text().splitlines():
        if line.startswith("events: "):
            keys = line.split()[1:]
        elif line.startswith("summary: "):
            totals = dict(zip(keys, map(int, line.split()[1:]), strict=True))
            break
    total = totals["Ir"]
    output = subprocess.check_output(
        ["callgrind_annotate", "--auto=no", "--threshold=100", "--show=Ir", callgrind], text=True
    )
    sites = []
    alloc = 0
    seen = 0
    by_function = Counter()
    for line in output.splitlines():
        parsed = re.match(r"^\s*([0-9,]+)\s+\(\s*[0-9.]+%\)\s+(.*)", line)
        if not parsed or parsed[2] == "PROGRAM TOTALS":
            continue
        count = int(parsed[1].replace(",", ""))
        text = parsed[2].split(" [")[0]
        source, _, function = text.partition(":")
        if "/malloc/" in source or source.endswith("/malloc.c"):
            alloc += count
        seen += count
        source = re.sub(r".*/rustc/[0-9a-f]+/library/", "std/", source.replace(str(ROOT) + "/", ""))
        by_function[source, function] += count
    assert total * 0.98 <= seen <= total, (seen, total)
    for (source, function), count in by_function.most_common(40):
        sites.append(
            dict(
                case=name,
                engine=engine,
                instructions=count,
                percent=100 * count / total,
                source=source,
                function=function,
            )
        )
    return (
        dict(
            case=name,
            engine=engine,
            steps=steps,
            Ir_per_step=total / steps,
            libc_malloc_pct=100 * alloc / total if alloc else None,
            d1_miss_per_step=(totals["D1mr"] + totals["D1mw"]) / steps,
            branch_miss_pct=100 * (totals["Bcm"] + totals["Bim"]) / (totals["Bc"] + totals["Bi"]),
            **totals,
        ),
        sites,
    )


def profiles(prototype, check):
    for case in CASES:
        for engine, binary in [
            ("inline", BIN / "shared"),
            ("tls", BIN / "local"),
            ("gc", BIN / "upstream"),
            ("prototype", prototype),
        ]:
            if not binary or (engine != "inline" and ("once" in case or "frozen" in case)):
                continue
            if engine == "prototype" and case not in ("vm", "graph"):
                continue
            if check and (engine != "inline" or case not in ("vm", "graph-hot", "hub-frozen")):
                continue
            yield case, engine, binary
    if check:
        for case in ("vm-send", "graph-hot", "hub-frozen"):
            yield case, "paced-slice", BIN / "shared"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("out", type=Path)
    p.add_argument("--results", type=Path)
    p.add_argument("--memcheck", action="store_true")
    p.add_argument("--prototype", type=Path, help="optional pre-pool ygc-lab shared binary")
    p.add_argument("--analyze", action="store_true")
    args = p.parse_args()
    assert __debug__
    out = args.out.resolve()
    out.mkdir(exist_ok=True, parents=True)
    results = args.results or out
    results.mkdir(exist_ok=True, parents=True)
    rows = []
    sites = []
    for case, engine, binary in profiles(args.prototype, args.memcheck):
        n = 32768
        filename = out / f"{case}-{engine}.cg"
        logfile = filename.with_suffix(".log")
        if not args.analyze:
            mode = "multi" if engine == "paced-slice" else "local" if case.startswith("hub") else "sync"
            tasks = 1 if mode == "sync" else 16
            command = ["valgrind", "--log-file=" + str(logfile)]
            if args.memcheck:
                command += MEMCHECK
            else:
                command += FLAGS + ["--callgrind-out-file=" + str(filename)]
            command += [
                binary.resolve(),
                "inline" if engine == "prototype" else engine,
                mode,
                case,
                str(n),
                "256" if mode == "sync" else "128",
                str(tasks),
                "3" if mode == "multi" else "1",
                "0",
            ]
            output = subprocess.check_output(
                command,
                cwd=ROOT,
                text=True,
                timeout=300,
                env=dict(os.environ, YGC_NO_PROBE="1", LC_ALL="C"),
            )
            checksum = int(
                next(line for line in output.splitlines() if line.startswith("RESULT ")).split()[1]
            )
            assert checksum == expected(family(case), n, tasks, mode == "sync")
        if args.memcheck:
            log = logfile.read_text()
            assert "ERROR SUMMARY: 0 errors" in log
            stats = {"case": case, "engine": engine}
            for k in ("definitely lost", "indirectly lost", "possibly lost", "still reachable"):
                m = re.search(k + r":\s+([0-9,]+) bytes", log)
                stats[k.replace(" ", "_")] = int(m[1].replace(",", "")) if m else 0
            rows.append(stats)
            print(*stats.values(), flush=True)
        else:
            total, top = summarize(filename, case, engine, n)
            rows.append(total)
            sites.extend(top)
            print(case, engine, total["Ir"], flush=True)
    if args.memcheck:
        write_table(results / "memcheck.csv", rows)
    else:
        write_table(results / "callgrind.csv", rows)
        write_table(results / "functions.csv", sites)


if __name__ == "__main__":
    main()
