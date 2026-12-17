#!/usr/bin/env python3
"""Run fresh, CPU-pinned processes in reproducibly shuffled blocks on Linux."""
import argparse
import gzip
import json
import os
from pathlib import Path
import random
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)

# Iterations, work per latency sample, warmup iterations. Shared across engines.
CASES = {
    "vm": (1048576, 512, 131072),
    "vm-borrow": (1048576, 512, 131072),
    "graph": (262144, 512, 65536),
    "graph-hot": (262144, 512, 65536),
    "graph-cold": (262144, 512, 65536),
    "leaf": (1048576, 512, 65536),
    "retain": (262144, 512, 65536),
    "swap": (4096, 8, 256),
}
ENGINES = ("old", "new", "fast", "sync", "old-array", "new-array", "go", "g1", "zgc", "v8")
BORROW = ("new", "fast", "by-ref", "new-array", "optional", "optional-ref")
CROSS = {"vm", "graph", "graph-hot", "graph-cold"}
METRICS = ("minor", "major", "traced", "remembered", "pages", "remarks", "mark_ns",
           "finalize_ns", "sweep_ns", "reserved", "slices", "incremental")


def schedule(suite):
    if suite in ("auto", "probes"):
        for case in CASES:
            if suite == "probes" and case not in CROSS:
                continue
            for engine in ENGINES:
                if engine in ("go", "g1", "zgc", "v8") and case not in CROSS:
                    continue
                if engine.endswith("-array") and (suite == "probes" or not case.startswith("graph")):
                    continue
                if engine == "fast" and not (case.startswith("graph") or case == "swap"):
                    continue
                if engine == "sync" and not (case.startswith("graph") or case == "retain"):
                    continue
                yield engine, case, "auto", 0
    elif suite == "borrowed":
        for case in ("graph", "graph-cold", "graph-hot"):
            for engine in BORROW:
                yield engine, case, "auto", 0
    elif suite == "controlled":
        for case in ("vm", "graph", "graph-cold", "graph-hot"):
            for engine, policy in (("old", "full"), ("new", "full"), ("new", "young")):
                yield engine, case, policy, 0
    elif suite == "threshold":
        for case in ("vm", "graph", "graph-hot", "leaf"):
            for engine in ("old", "new"):
                for size in (32768, 65536, 131072, 262144, 524288, 1048576):
                    yield engine, case, "auto", size


def program(engine, probes):
    if engine in ("g1", "zgc"):
        java = ["java", "-XX:ActiveProcessorCount=1", "-Xms32m", "-Xmx128m", "-Xbatch"]
        if engine == "g1":
            java += ["-XX:+UseG1GC"]
            if probes:
                java.append("-Xlog:gc:stdout")
        else:
            java += ["-XX:+UseZGC", "-XX:+ZGenerational"]
            if probes:
                java.append("-Xlog:gc+phases=info:stdout")
        return java + ["-cp", "bin", "Bench"]
    if engine == "v8":
        opts = ["--trace-gc-nvp"] if probes else []
        return ["node", "--expose-gc", "--max-old-space-size=128", *opts, "bench.js"]
    if engine == "go":
        return ["bin/go"]
    return ["bin/" + ("new" if engine == "sync" else engine) + ("-probe" if probes else "")]


def execute(argv, env):
    # A small native parent measures child RSS. Measuring the Python
    # subprocess directly would include the runner's inherited peak.
    result = subprocess.run(argv, env=env, capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError((argv, result.returncode, result.stderr[-3000:]))
    rss = int(re.search(r"^RSS (\d+)$", result.stdout, re.M).group(1))
    return result.stdout, rss

def run(job, suite, cpu, sample, quick):
    engine, case, policy, threshold = job
    n, batch, warm = CASES[case]
    if suite == "controlled":
        # The nursery-only run can accumulate floating old garbage. Use
        # the same exact teardown and count it separately for every engine.
        n, batch, warm = (65536, 512, 8192)
    if quick:
        n, warm = batch * 32, batch * 8
    probes = suite == "probes"
    args = ["taskset", "-c", str(cpu), "bin/rss", *program(engine, probes), case, str(n), str(batch), str(warm), policy]
    env = dict(os.environ, GOMAXPROCS="1", GOGC="100")
    for key in ("PROBES", "BENCH_THRESHOLD", "BENCH_SYNC", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS",
                "JDK_JAVA_OPTIONS", "GOMEMLIMIT", "NODE_OPTIONS"):
        env.pop(key, None)
    if engine == "sync":
        env["BENCH_SYNC"] = "1"
    if threshold:
        env["BENCH_THRESHOLD"] = str(threshold)
    if probes:
        env["PROBES"] = "1"
    out, rss = execute(args, env)
    parts = {}
    for line in out.splitlines():
        fields = line.split()
        if fields and fields[0] in {"RESULT", "BATCH", "PAUSE", "FULL", "PROBE", "METRICS", "GO"}:
            parts[fields[0]] = list(map(int, fields[1:]))
    checksum, elapsed, drain, cycles, heap = parts["RESULT"]
    assert len(parts["BATCH"]) == n // batch
    row = dict(suite=suite, sample=sample, engine=engine, case=case, policy=policy,
               threshold=threshold, count=n, batch_size=batch, warm=warm, warm_rounds=3, cpu=cpu,
               checksum=checksum, ns=elapsed, drain_ns=drain, cycles=cycles, heap_bytes=heap,
               peak_rss_kib=rss, batch_ns=parts["BATCH"], pause_ns=parts.get("PAUSE", []))
    if engine == "go":
        row["go"] = dict(zip(["pause_ns", "mallocs", "allocated_bytes"], parts["GO"], strict=True))
    if probes:
        if engine in ("g1", "zgc", "v8"):
            timed = out.split("BEGIN\n", 1)[1].split("END\n", 1)[0]
            pattern = r"pause=([0-9.]+) " if engine == "v8" else r"Pause [^\n]*? ([0-9.]+)ms"
            row["pause_ns"] = [round(float(ms)*1e6) for ms in re.findall(pattern, timed)]
        else:
            row["pause_ns"] = parts["PROBE"]
            if "FULL" in parts:
                row["full"] = parts["FULL"]
                assert len(row["full"]) == len(row["pause_ns"])
            if "METRICS" in parts:
                row["metrics"] = dict(zip(METRICS, parts["METRICS"], strict=True))
                assert sum(row["full"]) == row["metrics"]["major"]
    if policy != "auto":
        assert len(row["pause_ns"]) == n // batch
    return row


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--cpu", type=int, default=min(os.sched_getaffinity(0)))
    p.add_argument("--reps", type=int, default=9)
    p.add_argument("--seed", type=int, default=20261217)
    p.add_argument("--suite", choices=["auto", "probes", "controlled", "threshold", "borrowed"], default="auto")
    p.add_argument("--engines", nargs="+", choices=sorted(set(ENGINES + BORROW)))
    p.add_argument("--cases", nargs="+", choices=CASES)
    p.add_argument("--quick", action="store_true")
    p.add_argument("--out", type=Path)
    opt = p.parse_args()
    output = opt.out or Path("results", opt.suite + ".jsonl.gz")
    output.parent.mkdir(parents=True, exist_ok=True)
    rng = random.Random(opt.seed)
    jobs = [j for j in schedule(opt.suite) if (not opt.engines or j[0] in opt.engines)
            and (not opt.cases or j[1] in opt.cases)]
    assert jobs
    expected = {}
    with gzip.open(output, "wt") as handle:
        for sample in range(opt.reps):
            rng.shuffle(jobs)
            for job in jobs:
                r = run(job, opt.suite, opt.cpu, sample, opt.quick)
                key = (r["case"].replace("vm-borrow","vm"), r["count"])
                assert expected.setdefault(key, r["checksum"]) == r["checksum"], job
                print(json.dumps(r, separators=(",", ":")), file=handle, flush=True)
            print(output, sample + 1, "/", opt.reps, "checked", len(jobs), flush=True)
