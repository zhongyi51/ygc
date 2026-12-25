#!/usr/bin/env python3
"""Fresh-process, randomized paired runs. Benchmarked binaries never overlap."""
import argparse
from dataclasses import asdict, replace
from datetime import datetime, timezone
import gzip
import json
import os
from pathlib import Path
import platform
import random
import subprocess
import sys
import time

from build import DEFAULT, ROOT, STOCK, TOKIO, NAMES, digest
from overlay import BOUNDARY

sys.path.insert(0, str(ROOT / "shared/tools"))
import measure as m  # noqa: E402

SEED = 0x594743
CASES = ("vm", "vm-borrow", "graph", "graph-hot")
ALL = (*CASES, "hub", "vm-send")
SERVICE = ("service", "light")
MODES = dict(direct=CASES, sync=CASES, multi=ALL, local=("vm", "graph-hot", "hub"),
             paced=("vm", "graph-hot", "hub", "vm-send"),
             service=("vm", "vm-borrow", "hub", "timer"), light=("vm", "hub"))
OPS = ("borrowed", "deref", "clone_drop", "cell_read", "cell_write", "set_edge")
CONTENDED = ("core", "cell", "await", "fast-await", "block", "handoff", "both", "both-await", *BOUNDARY)


def plan():
    for mode, cases in MODES.items():
        for case in cases:
            names = list(STOCK)
            if mode != "direct" and case in ("vm", "graph", "graph-hot", "hub"):
                names.append("escape")
            if mode == "multi" or (mode in SERVICE and case in ("vm", "hub")):
                names.extend(v for v in TOKIO if v not in BOUNDARY)
            if mode == "local":
                names.extend(("cell", "await", "fast-await", "both"))
            if case == "hub":
                names.extend(BOUNDARY)
            yield mode, case, names
    for case in ("one", "many"):
        yield "sharing", case, list(STOCK)
    yield "convoy", "readers", list(CONTENDED)
    yield "ops", "primitive", list(STOCK)


def job(mode, case, variant, quick):
    sync = mode in ("direct", "sync")
    suite = ("sync" if sync else "service" if mode in SERVICE
             else "share" if case in ("hub", "vm-send") else "tokio")
    runtime = "sync" if sync else "local" if mode == "local" else "multi"
    engine = "paced-slice" if mode == "paced" else "bg"
    if case == "timer":
        engine = "clock"
    j = next(j for j in m.jobs(suite) if (j.mode, j.case, j.engine) == (runtime, case, engine))
    if mode == "light":
        # Keep the driver, timer and request count unchanged. Vary only
        # the CPU work in each half of the handler.
        j = replace(j, count=j.count // 4, warm=j.warm // 4, batch_size=j.batch_size // 4)
    if variant == "escape":
        # Change the allocation policy only, NOT count, warmup, lanes or the
        # integer oracle. The standard vm-borrow case otherwise runs 4x longer.
        j = replace(j, case={"vm": "vm-borrow", "hub": "hub-frozen"}.get(case, case))
    if quick:
        if mode in SERVICE:
            j = replace(j, count=128*j.batch_size, tasks=128, warm=16*j.batch_size)
        else:
            j = replace(j, count=32768, warm=4096)
    return j


def verify(r, quick):
    mode, case, name = r["group"], r["scenario"], r["variant"]
    if mode == "ops":
        assert tuple(r["ops"]) == OPS
        assert all(n == 2**18 and ns > 0 for n, ns in r["ops"].values())
        return
    if mode == "sharing":
        assert r["threads"] == 4 and r["batch"] == 256
        assert len(r["samples"]) == 4 * (64 if quick else 2048)
        assert 0 < max(r["samples"]) <= r["wall_ns"]
        return
    if mode == "convoy":
        x = r["samples"]
        assert r["started_threads"] >= 3
        assert set(x) == {"hold", "probe", "readers"}
        assert all(len(v) == (32 if quick else 512) and min(v) >= 0 for v in x.values())
        assert all(a <= b for a, b in zip(x["hold"], x["readers"], strict=True))
        return
    j = job(mode, case, name, quick)
    assert all(r[k] == v for k, v in asdict(j).items())
    if mode == "direct":
        assert len(r["samples"]["batch"]) * j.batch_size == j.count
        assert 0 < sum(r["samples"]["batch"]) <= r["wall_ns"]
        assert r["checksum"] == m.expected(m.family(case), j.count, 1, True)
        assert r["drain_ns"] >= 0 and r["rss_kib"] > 0
        return
    verify_lab(r, j, case, name, quick)


def expected_allocations(j, case, name):
    n = m.allocations(j.case, j.count, j.tasks, j.mode == "sync")
    if name == "escape" and case == "graph":
        n -= 2 * (j.count - j.tasks * ((j.count // j.tasks + 7) // 8))
    if name in BOUNDARY:
        assert case == "hub"
        n -= 1  # bank ownership moved from Gc to Arc
    return n


def verify_lab(r, j, case, name, quick=False):
    if (name == "escape" and case == "graph") or name in BOUNDARY:
        assert r["reclaimed"] == expected_allocations(j, case, name)
        r = r.copy()
        del r["reclaimed"]  # handled just above, all other checks unchanged
    m.verify(r)
    if case == "hub":
        assert r["cross_lane"] > 0
    if case == "vm-send" and j.workers > 1 and not quick:
        assert r["remote"] > 0


def one(mode, case, name, cpus, quick):
    prefix = ["taskset", "-c", cpus]

    def launch(cmd, j=None):
        return subprocess.check_output(cmd, text=True, timeout=180, env=m.environment(j) if j else None)

    if mode == "ops":
        text = launch([*prefix, m.BIN / f"ops-{name}"])
        return {"ops": {key: [int(n), int(ns)] for key, n, ns in map(str.split, text.splitlines())}}
    if mode == "sharing":
        lines = launch([*prefix, m.BIN / f"sharing-{name}", case, "64" if quick else "2048"])
        head, values = lines.splitlines()
        ns, batch, threads = map(int, head.split())
        return dict(wall_ns=ns, batch=batch, threads=threads, samples=list(map(int, values.split())))
    if mode == "convoy":
        text = launch([*prefix, m.BIN / f"convoy-{name}", "32" if quick else "512"])
        head, *rows = text.splitlines()
        assert head.startswith("THREADS ")
        values = zip(*(map(int, v.split()) for v in rows), strict=True)
        return dict(started_threads=int(head.split()[1]),
                    samples=dict(zip(("hold", "probe", "readers"), values, strict=True)))
    j = job(mode, case, name, quick)
    if mode == "direct":
        text = launch([*prefix, m.BIN / "rss", m.BIN / f"direct-{name}",
                       j.case, str(j.count), str(j.batch_size)], j)
        head, batches, rss, cpu = text.splitlines()
        flag, checksum, wall, drain = head.split()
        assert flag == "true" and rss.startswith("RSS ") and cpu.startswith("CPU_US ")
        return dict(asdict(j), checksum=int(checksum), wall_ns=int(wall), drain_ns=int(drain),
                    rss_kib=int(rss.split()[1]), process_cpu_us=sum(map(int, cpu.split()[1:])),
                    samples={"batch": list(map(int, batches.split()))})
    argv = m.cmd(j, cpus)
    argv[4] = m.BIN / f"lab-{name}"
    return m.parse(j, launch(argv, j))


def machine():
    def info(path):
        file = Path(path)
        return file.read_text().strip() if file.is_file() else None
    return dict(arch=platform.machine(), os=platform.system(), kernel=platform.release(),
                cpu=next((x.split(":", 1)[1].strip() for x in info("/proc/cpuinfo").splitlines()
                          if x.startswith("model name")), None),
                cpu_max=info("/sys/fs/cgroup/cpu.max"), memory_max=info("/sys/fs/cgroup/memory.max"),
                python=platform.python_version(), libc=list(platform.libc_ver()))


def order(rep):
    rng = random.Random(SEED + rep)
    groups = list(plan())
    rng.shuffle(groups)
    for mode, case, names in groups:
        rng.shuffle(names)
        for variant in names:
            yield mode, case, variant


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--work", type=Path, default=DEFAULT)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--reps", type=int, default=31)
    ap.add_argument("--cpus", default="0-3")
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--resume", action="store_true")
    args = ap.parse_args()
    assert args.reps > 0 and __debug__
    start = time.monotonic()
    out = args.out
    out.mkdir(exist_ok=True, parents=True)
    build = json.loads((args.work / "build.json").read_text())
    assert set(build["variants"]) == set(NAMES), "Build all variants first"
    for k in ("empty_cell", "optional_edge", "vec_cell", "frame_bytes", "node_bytes"):
        assert build["variants"]["cell"]["layout"][k] == build["variants"]["padded"]["layout"][k]
    m.BIN = args.work.resolve() / "bin"
    assert digest(m.BIN / "rss") == build["rss"]
    seen = set()
    for v in build["variants"].values():
        for file, value in v["binaries"].items():
            assert digest(m.BIN / file) == value and value not in seen, file
            seen.add(value)
    settings = dict(build=build, host=machine(), seed=SEED, cpus=args.cpus, quick=args.quick,
                    reps=args.reps, per_rep=len(list(order(1))))
    config = out / "settings.json"
    if config.exists():
        assert args.resume and json.loads(config.read_text()) == settings, "Use a fresh output directory"
    else:
        config.write_text(json.dumps(settings, indent=2) + "\n")
    print("Preparing independent integer oracles", flush=True)
    for mode, cases in MODES.items():
        for case in cases:
            j = job(mode, case, "core", args.quick)
            m.expected(m.family(case), j.count, j.tasks, j.mode == "sync")
    for rep in range(1, args.reps + 1):
        path = out / f"samples-{rep:03}.jsonl.gz"
        if args.resume and path.exists():
            continue
        tmp = path.with_suffix(".partial")
        with gzip.open(tmp, "wt", compresslevel=2) as f:
            for pos, (mode, case, variant) in enumerate(order(rep)):
                before = m.throttled()
                try:
                    result = one(mode, case, variant, args.cpus, args.quick)
                    result.update(group=mode, scenario=case, variant=variant, rep=rep, position=pos,
                                  throttled_us=m.throttled() - before)
                    verify(result, args.quick)
                except Exception:
                    print(f"Failed at {rep=} {pos=} {mode=} {case=} {variant=}", flush=True)
                    raise
                f.write(json.dumps(result, separators=(",", ":")) + "\n")
        tmp.replace(path)
        print(datetime.now(timezone.utc).isoformat(), f"{rep}/{args.reps}",
              f"{time.monotonic()-start:.1f}s", flush=True)


if __name__ == "__main__":
    main()
