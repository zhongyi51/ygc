#!/usr/bin/env python3
"""Separate Linux x86-64 thread CPU profiles. Never enable these during timings."""
import argparse
from collections import Counter, defaultdict
import gzip
import json
from pathlib import Path
import random
import shutil
import subprocess

from build import DEFAULT, digest
from run import SEED, job, m, verify_lab
from tables import save
import sample as pc

SHORT_US = (1319, 1613, 1999, 2357, 2549)
# The host coalesces many short CPU timers. Replicate at slower rates and
# use more periods to keep roughly the same number of delivered samples.
PERIODS_US = (7027, 7489, 7907, 8377, 8923, 9461, 9901, 10453, 11113, 11717, 12409)
CASES = ("vm", "graph", "graph-hot", "hub")
VARIANTS = ("parking", "core", "both", "escape")


def bucket(module, frames):
    # Generic drop glue contains GcCell in its type arguments. It need not
    # acquire a lock. Classify by the operation before falling back to the
    # original study's symbol groups.
    if module == "libc.so.6" and any(sym in ("syscall", "__GI_syscall") for sym, _ in frames):
        # An instruction pointer inside the generic libc entry point does
        # not identify a particular syscall, e.g. a futex or an mmap.
        return "libc syscall"
    if module == "pc_shared":
        for symbol, file in frames:
            if "Gc<T> as core::" in symbol and symbol.endswith(("::clone", "::drop")):
                return "handle clone/drop"
            if "tokio::sync::" in symbol or "ygc_shared::bridge::" in symbol:
                return "Tokio synchronization"
            if "parking_lot" in symbol or "lock_api::" in symbol:
                return "cell and lock"
            if "drop_in_place" in symbol or "Record<T>::destroy" in symbol:
                return "drop glue"
            if symbol.startswith("ygc_shared::collector::") and "/collector.rs:" in file:
                return "other collector"
    return pc.bucket(module, frames)


def profile(binary, case, variant, period, cpus):
    j = job("multi", case, variant, False)
    j = m.replace(j, suite="profile", count=(4 if case == "vm" else 2)*m.M, warm=m.M//4)
    cmd = m.cmd(j, cpus)
    cmd[4] = binary
    text = subprocess.check_output(cmd, text=True, timeout=240,
                                   env=dict(m.environment(j), YGC_SAMPLE_US=str(period)))
    row = m.parse(j, text)
    verify_lab(row, j, case, variant)
    threads = {}
    for line in text.splitlines():
        if line.startswith("THREAD "):
            _, tid, role, cpu, n, lost = line.split()
            threads[tid] = dict(role=role, cpu_ns=int(cpu), expected=int(n), lost=int(lost), pcs=[])
        if line.startswith("PC "):
            _, tid, module, addr = line.split()
            threads[tid]["pcs"].append([module, int(addr, 16)])
    assert Counter(t["role"] for t in threads.values()) == {
        "pc_shared": 1, "tokio-rt-worker": 3, "ygc-collector": 1}
    assert all(len(t["pcs"]) == t["expected"] for t in threads.values())
    return dict(variant=variant, case=case, us=period, cpus=cpus, checksum=row["checksum"],
                ops=j.count, cpu_ns=row["cpu_ns"], threads=list(threads.values()))


def collect(work, out, cpus, debug, periods):
    metadata = json.loads((out / "settings.json").read_text())["build"]
    m.BIN = work / "bin"
    raw = defaultdict(list)
    runs = [(v, c) for v in VARIANTS for c in CASES]
    rng = random.Random(SEED)
    for v in VARIANTS:
        binary = m.BIN / ("sample-" + v)
        assert digest(binary) == metadata["variants"][v]["binaries"][binary.name]
        dest = work / v / "pc_shared"
        dest.parent.mkdir(exist_ok=True)
        shutil.copy2(binary, dest)
    (out / "cpu-periods.json").write_text(json.dumps(list(periods)) + "\n")
    for period in periods:
        rng.shuffle(runs)
        for v, c in runs:
            raw[v].append(profile(work / v / "pc_shared", c, v, period, cpus))
            with gzip.open(out / f"pc-{v}.jsonl.gz", "at" if len(raw[v]) > 1 else "wt") as f:
                f.write(json.dumps(raw[v][-1], separators=(",", ":")) + "\n")
            print(v, c, period, "us", flush=True)
    for v, rows in raw.items():
        resolved = pc.resolve(rows, work / v / "pc_shared", debug)
        pc.write_symbols(out / f"symbols-{v}.jsonl.gz", resolved)


def summarize(out, check):
    periods = tuple(json.loads((out / "cpu-periods.json").read_text()))
    assert periods in (SHORT_US, PERIODS_US)
    cpus = json.loads((out / "settings.json").read_text())["cpus"]
    result = []
    totals = []
    for v in VARIANTS:
        symbols = pc.read_symbols(out / f"symbols-{v}.jsonl.gz")
        left = {(c, p) for c in CASES for p in periods}
        cpu, hits, lost, counts = Counter(), Counter(), Counter(), Counter()
        with gzip.open(out / f"pc-{v}.jsonl.gz", "rt") as f:
            for r in map(json.loads, f):
                case = r["case"]
                left.remove((case, r["us"]))
                assert r["variant"] == v and r["cpus"] == cpus
                assert r["ops"] == (4 if case == "vm" else 2) * m.M
                assert Counter(t["role"] for t in r["threads"]) == {
                    "pc_shared": 1, "tokio-rt-worker": 3, "ygc-collector": 1}
                assert r["checksum"] == m.expected(m.family(case), r["ops"], 16, False)
                for t in r["threads"]:
                    role = {"pc_shared": "main", "tokio-rt-worker": "worker",
                            "ygc-collector": "collector"}[t["role"]]
                    assert t["expected"] == len(t["pcs"]) and t["lost"] >= 0
                    key = case, role
                    cpu[key] += t["cpu_ns"]
                    hits[key] += len(t["pcs"])
                    lost[key] += t["lost"]
                    for mod, addr in t["pcs"]:
                        counts[case, role, bucket(mod, symbols[mod, addr])] += 1
        assert not left
        for (c, role), n in sorted(hits.items()):
            totals.append(dict(variant=v, scenario=c, role=role, cpu_ms=cpu[c, role]/1e6,
                               samples=n, missed=lost[c, role]))
        for (c, role, name), n in sorted(counts.items(), key=lambda x: (*x[0][:2], -x[1], x[0][2])):
            result.append(dict(variant=v, scenario=c, role=role, category=name, samples=n,
                               pct=f"{100*n/hits[c, role]:.3f}"))
    save(out / "cpu-threads.csv", totals, check)
    save(out / "cpu-profile.csv", result, check)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("action", choices=("collect", "verify"))
    ap.add_argument("--work", type=Path, default=DEFAULT)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--debug", type=Path, help="optional .build-id root for glibc debug info")
    ap.add_argument("--cpus", default="0-3")
    ap.add_argument("--short", action="store_true", help="repeat the five short-period controls")
    opt = ap.parse_args()
    if opt.action == "collect":
        collect(opt.work.resolve(), opt.out, opt.cpus, opt.debug, SHORT_US if opt.short else PERIODS_US)
    summarize(opt.out, opt.action == "verify")
