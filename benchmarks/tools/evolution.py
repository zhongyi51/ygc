#!/usr/bin/env python3
"""Compare the last release candidate with this one, using identical workloads."""
import argparse
import csv
import gzip
import hashlib
import json
import math
import os
import random
import shutil
import statistics as st
import subprocess
import tempfile
from pathlib import Path

from reference import expected

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ROOT / "tools"
WORK = ROOT / "tmp" / "evolution"
BIN = WORK / "bin"
BEFORE = "0ffc8f7"
CASES = {
    "vm": (1048576, 131072),
    "vm-borrow": (1048576, 131072),
    "graph-cold": (262144, 65536),
    "graph": (262144, 65536),
    "graph-hot": (262144, 65536),
    "graph-shift": (262144, 65536),
    "old-edges": (262144, 65536),
    "ast": (1048576, 65536),
    "cache": (1048576, 65536),
    "leaf": (1048576, 65536),
    "retain": (262144, 65536),
}
FIELDS = ("batch ns mark_ns finalize_ns sweep_ns minor major marks reclaimed "
          "traced remembered sweeps bulk pending").split()
METRICS = ("minor major traced remembered pages remarks mark_ns finalize_ns "
           "sweep_ns reserved marks incremental").split()
EXTRA = "sweeps bulk bulk_bytes cohorts aged_reclaimed timed_yields pending finalized".split()
CONCURRENT = "jobs merged visits captured cached fallback skipped".split()
WORKER_SETTINGS = """
    if std::env::var_os("BENCH_WORKER").is_some() {
        heap::set_concurrent_marking(true);
    }
"""
WORKER_COUNTERS = """
    report("WORKER", &[
        (after.concurrent_jobs - before.concurrent_jobs) as u128,
        (after.concurrent_marks - before.concurrent_marks) as u128,
        (after.concurrent_visits - before.concurrent_visits) as u128,
        (after.captured_pages - before.captured_pages) as u128,
        (after.cached_pages - before.cached_pages) as u128,
        (after.concurrent_fallbacks - before.concurrent_fallbacks) as u128,
        (after.concurrent_skipped - before.concurrent_skipped) as u128,
    ]);
"""
SETTINGS = """
    if let Ok(mode) = std::env::var("BENCH_POLICY") {
        use heap::NurseryPolicy::*;
        heap::set_nursery_policy(match mode.as_str() {
            "eager" => Eager,
            "two" => TwoPass,
            "adaptive" => Adaptive,
            _ => unreachable!(),
        });
    }
    if let Ok(us) = std::env::var("BENCH_SLICE_US") {
        heap::set_slice_target(Some(std::time::Duration::from_micros(us.parse().unwrap())));
    }
"""
GAUGES = """
    assert_eq!(heap::metrics().pending_drops, 0);
    assert_eq!(heap::metrics().reserved_bytes, 0);
    report("EXTRA", &[
        (after.sweep_slices - before.sweep_slices) as u128,
        (after.bulk_promotions - before.bulk_promotions) as u128,
        (after.bulk_promoted_bytes - before.bulk_promoted_bytes) as u128,
        (after.survivor_cohorts - before.survivor_cohorts) as u128,
        (after.aged_reclaimed_bytes - before.aged_reclaimed_bytes) as u128,
        (after.timed_yields - before.timed_yields) as u128,
        after.pending_drops as u128,
        (after.finalized_objects - before.finalized_objects) as u128,
    ]);
"""


def replace(text, old, new):
    assert text.count(old) == 1, old
    return text.replace(old, new)


def instrument(base, current, concurrent):
    path = base / "src/gc.rs"
    gc = replace(path.read_text(), "fn auto_collect(&mut self) {", "fn run_auto_collect(&mut self) {")
    timer = (TOOLS / "profile_entry.rs").read_text()
    if not current:
        for member in ("sweep_slices", "bulk_promotions"):
            timer = replace(timer, f"(m.{member} - prior.{member}) as u64", "0")
        timer = replace(timer, "m.pending_drops as u64", "0")
    path.write_text(gc + "\n" + timer)
    with (base / "src/lib.rs").open("a") as lib:
        lib.write("\npub use gc::{reset_entries, select_batch, take_entries};\n")
    path = base / "benchmarks/src/main.rs"
    main = replace(path.read_text(), "    let initial = heap::stats()",
                   "    heap::reset_entries();\n    let initial = heap::stats()")
    main = replace(main, "            let start = Instant::now();\n            for i in base",
                   "            heap::select_batch((base / self.batch + 1) as u64);\n"
                   "            let start = Instant::now();\n            for i in base")
    main = replace(main, '    report("BATCH", &run.latencies);',
                   '    report("BATCH", &run.latencies);\n'
                   '    for entry in heap::take_entries() { report("EVENT", &entry.map(u128::from)); }'
                   + (GAUGES if current else "") + (WORKER_COUNTERS if concurrent else ""))
    path.write_text(main)


def copy_inputs(source, dest):
    for item in ["src", "ygc_derive", "benches"]:
        shutil.copytree(source / item, dest / item, ignore=shutil.ignore_patterns("target"))
    for item in ["Cargo.toml", "Cargo.lock"]:
        shutil.copyfile(source / item, dest / item)
    bench = dest / "benchmarks"
    (bench / "tools").mkdir(parents=True)
    for item in ["Cargo.toml", "Cargo.lock", "tools/degree.rs"]:
        shutil.copyfile(ROOT / item, bench / item)
    shutil.copytree(ROOT / "src", bench / "src")


def build_one(src, label):
    current = label != "before"
    worker = label == "worker"
    with tempfile.TemporaryDirectory(dir=WORK) as tmp:
        base = Path(tmp)
        copy_inputs(src, base)
        if current:
            main = base / "benchmarks/src/main.rs"
            marker = '    if mode != "auto" {'
            prologue = SETTINGS + (WORKER_SETTINGS if worker else "")
            main.write_text(replace(main.read_text(), marker, prologue + marker))
        for probe in (False, True):
            if probe:
                instrument(base, current, worker)
            name = label + ("-probe" if probe else "")
            target = WORK / "target" / label
            features = "new,profile" if probe else "new"
            if worker:
                features += ",ygc/concurrent"
            subprocess.run(["cargo", "build", "--locked", "--release", "--no-default-features",
                            "--features", features, "--bin", "ygc-bench",
                            "--target-dir", target], cwd=base / "benchmarks", check=True)
            shutil.copy2(target / "release/ygc-bench", BIN / name)


def build(args):
    BIN.mkdir(exist_ok=True, parents=True)
    subprocess.run(["cc", "-O2", "-o", BIN / "rss", TOOLS / "rss.c"], check=True)
    if not (args.current_only or args.worker_only):
        if args.baseline:
            build_one(args.baseline.resolve(), "before")
        else:
            with tempfile.TemporaryDirectory(dir=WORK) as tmp:
                archive = subprocess.check_output(["git", "archive", BEFORE, "Cargo.toml", "Cargo.lock",
                                                   "src", "ygc_derive", "benches"], cwd=ROOT.parent)
                subprocess.run(["tar", "-xf", "-", "-C", tmp], input=archive, check=True)
                build_one(Path(tmp), "before")
    if not args.worker_only:
        build_one(ROOT.parent, "after")
    if args.worker or args.worker_only:
        build_one(ROOT.parent, "worker")
    for f in sorted(BIN.iterdir()):
        print(hashlib.sha256(f.read_bytes()).hexdigest(), f.name)


def check_probe(parts, events, row):
    m = dict(zip(METRICS, parts["METRICS"], strict=True))
    if "WORKER" in parts:
        m.update(zip(CONCURRENT, parts["WORKER"], strict=True))
        assert m["merged"] <= m["jobs"]
    if "EXTRA" in parts:
        m.update(zip(EXTRA, parts["EXTRA"], strict=True))
    assert row["cycles"] == m["major"] + m["minor"]
    batch = [0] * len(row["batch_ns"])
    for e in events:
        assert len(e) == len(FIELDS)
        assert e[1] >= sum(e[2:5])
        if e[0]:
            batch[e[0] - 1] += e[1]
    for field in ("mark_ns", "finalize_ns", "sweep_ns", "minor", "major",
                  "traced", "remembered", "marks", "sweeps", "bulk"):
        assert sum(e[FIELDS.index(field)] for e in events) == m.get(field, 0), field
    assert all(gc <= ns for gc, ns in zip(batch, row["batch_ns"], strict=True))
    assert events[-1][-1] == m.get("pending", 0)
    row.update(metrics=m, events=events)


def run(cpu, spec, sample, seed, quick):
    engine, case, probe = spec
    n, warm = CASES[case]
    if quick:
        n, warm = 65536, 16384
    version = "before" if engine == "before" else "after"
    if engine in ("concurrent", "compiled"):
        version = "worker"
    program = BIN / (version + ("-probe" if probe else ""))
    env = {k: v for k, v in os.environ.items() if not k.startswith("BENCH_")}
    if engine in ("eager", "two"):
        env["BENCH_POLICY"] = engine
    elif engine.startswith("us"):
        assert int(engine[2:]) > 0
        env["BENCH_SLICE_US"] = engine[2:]
    elif engine == "concurrent":
        env["BENCH_WORKER"] = "1"
    elif engine == "sync":
        env["BENCH_SYNC"] = "1"
    else:
        assert engine in ("before", "after", "compiled")
    args = ["taskset", "-c", str(cpu), BIN / "rss", program,
            case, str(n), "512", str(warm), "auto"]
    raw = subprocess.check_output(args, env=env, text=True)
    parts, events = {}, []
    for line in raw.splitlines():
        key, *values = line.split()
        values = list(map(int, values))
        if key == "EVENT":
            events.append(values)
        else:
            parts[key] = values
    checksum, ns, drain, cycles, live = parts["RESULT"]
    assert checksum == expected(case, n), (spec, checksum, expected(case, n))
    assert len(parts["BATCH"]) * 512 == n and sum(parts["BATCH"]) <= ns
    row = dict(engine=engine, case=case, sample=sample, probe=probe, seed=seed,
               cpu=cpu, count=n, warm=warm, checksum=checksum, ns=ns, drain_ns=drain,
               cycles=cycles, live=live, rss_kib=parts["RSS"][0], batch_ns=parts["BATCH"])
    if probe:
        check_probe(parts, events, row)
    return row


def measure(args):
    args.out.mkdir(exist_ok=True, parents=True)
    rng = random.Random(args.seed)
    jobs = [(engine, case, probe) for case in args.cases for engine in args.engines
            for probe in (False, True) if (args.probes if probe else args.reps) > 0]
    for case in args.cases:
        expected(case, 65536 if args.quick else CASES[case][0])
    with gzip.open(args.out / "runs.jsonl.gz", "wt") as out:
        for sample in range(max(args.reps, args.probes)):
            rng.shuffle(jobs)
            for job in jobs:
                if sample < (args.probes if job[2] else args.reps):
                    row = run(args.cpu, job, sample, args.seed, args.quick)
                    print(json.dumps(row, separators=(",", ":")), file=out, flush=True)
            print(f"Finished round {sample + 1} of {max(args.reps, args.probes)}", flush=True)


def quantile(values, p=.99):
    ordered = sorted(values)
    return ordered[math.ceil(p * len(ordered)) - 1]


def write(path, rows):
    if not rows:
        return
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, rows[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def probe_summary(key, group):
    batches = []
    pauses = []
    peaks = []
    for r in group:
        ns = [0] * len(r["batch_ns"])
        for e in r["events"]:
            pauses.append(e[1])
            if e[0]:
                ns[e[0]-1] += e[1]
        peaks.append(max(e[1] for e in r["events"]))
        batches.append(quantile(ns))
    med = st.median
    def us(v):
        return round(v / 1000, 3)
    def ms(v):
        return round(v / 1e6, 3)
    def metric(field):
        return med(r["metrics"].get(field, 0) for r in group)
    return dict(**key, events=len(pauses), gc_p99_us=us(quantile(pauses)),
                gc_p999_us=us(quantile(pauses, .999)), gc_max_us=us(max(pauses)),
                gc_median_max_us=us(med(peaks)), gc_batch_p99_us=us(med(batches)),
                gc_ms=ms(med(sum(e[1] for e in r["events"]) for r in group)),
                mark_ms=ms(metric("mark_ns")), finalize_ms=ms(metric("finalize_ns")),
                sweep_ms=ms(metric("sweep_ns")), traced=metric("traced"),
                remembered=metric("remembered"), minor=metric("minor"), major=metric("major"),
                mark_slices=metric("marks"), sweep_slices=metric("sweeps"),
                bulk=metric("bulk"), cohorts=metric("cohorts"), aged_bytes=metric("aged_reclaimed"),
                yields=metric("timed_yields"), pending_at_end=metric("pending"),
                pending_peak=med(max(e[-1] for e in r["events"]) for r in group),
                **{k: metric(k) for k in CONCURRENT})


def stage_summary(key, group):
    kinds = {}
    for r in group:
        for event in r["events"]:
            e = dict(zip(FIELDS, event, strict=True))
            if e["sweeps"]:
                label = "sweep"
            elif e["major"] or (e["marks"] and e["pending"]):
                label = "commit"
            elif e["marks"]:
                label = "mark"
            elif e["bulk"]:
                label = "bulk"
            else:
                label = "minor"
            if label not in ("minor", "bulk") and e["minor"]:
                label += "+minor"
            kinds.setdefault(label, []).append(e)
    for stage, sample in sorted(kinds.items()):
        durations = [e["ns"] for e in sample]
        yield dict(**key, stage=stage, n=len(sample),
                   p50_us=quantile(durations, .5)/1000, p99_us=quantile(durations)/1000,
                   max_us=max(durations)/1000, share_pct=round(100 * sum(durations) /
                       sum(e[1] for r in group for e in r["events"]), 2))


def clean_summary(key, group):
    def med(f):
        return round(st.median(f(r) for r in group), 3)
    return dict(**key, ms=med(lambda r: r["ns"]/1e6),
                ms_with_drain=med(lambda r: (r["ns"] + r["drain_ns"])/1e6),
                drain_ms=med(lambda r: r["drain_ns"]/1e6),
                batch_p99_us=med(lambda r: quantile(r["batch_ns"])/1e3),
                batch_max_us=med(lambda r: max(r["batch_ns"])/1e3),
                peak_rss_mib=med(lambda r: r["rss_kib"]/1024))


def analyze(args):
    groups = {}
    for folder in args.combine or [args.out]:
        with gzip.open(folder / "runs.jsonl.gz", "rt") as f:
            for line in f:
                r = json.loads(line)
                assert r["checksum"] == expected(r["case"], r["count"])
                groups.setdefault((r["case"], r["engine"], r["probe"]), []).append(r)
    args.out.mkdir(exist_ok=True, parents=True)
    clean, probes, stages = [], [], []
    for (case, engine, probe), group in sorted(groups.items()):
        assert len({(r["seed"], r["sample"]) for r in group}) == len(group)
        assert len({r["count"] for r in group}) == 1
        key = dict(case=case, engine=engine, runs=len(group))
        if probe:
            probes.append(probe_summary(key, group))
            stages.extend(stage_summary(key, group))
        else:
            clean.append(clean_summary(key, group))
    write(args.out / "app.csv", clean)
    write(args.out / "pauses.csv", probes)
    write(args.out / "stages.csv", stages)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["build", "run", "analyze"])
    parser.add_argument("--baseline", type=Path, help="unpacked ygc tree at " + BEFORE)
    parser.add_argument("--current-only", action="store_true")
    parser.add_argument("--worker", action="store_true")
    parser.add_argument("--worker-only", action="store_true")
    parser.add_argument("--cases", nargs="+", choices=CASES, default=list(CASES))
    parser.add_argument("--engines", nargs="+", default=["before", "after"])
    parser.add_argument("--out", type=Path, default=WORK / "results")
    parser.add_argument("--combine", type=Path, nargs="+")
    parser.add_argument("--cpu", default=str(min(os.sched_getaffinity(0))))
    parser.add_argument("--seed", type=int, default=123028)
    parser.add_argument("--reps", type=int, default=15)
    parser.add_argument("--probes", type=int, default=9)
    parser.add_argument("--quick", action="store_true")
    opt = parser.parse_args()
    if opt.action == "build":
        build(opt)
    else:
        if opt.action == "run":
            measure(opt)
        analyze(opt)
