#!/usr/bin/env python3
"""Compare the last release candidate with this one, using identical workloads."""
import argparse
import csv
import gzip
import hashlib
import json
import math
import os
import platform
import random
import shutil
import statistics as st
import subprocess
import tempfile
from pathlib import Path

import pool_effect
from paired import compare
from reference import expected

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ROOT / "tools"
WORK = ROOT / "tmp" / "evolution"
BIN = WORK / "bin"
BEFORE = "0ffc8f7"
POOL_CONTROL = "cb5adf1"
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
          "traced remembered sweeps bulk old_ns snapshot_ns dirty_ns gray_pages "
          "gray_slots pending").split()
METRICS = ("minor major traced remembered pages remarks mark_ns finalize_ns "
           "sweep_ns reserved marks incremental").split()
EXTRA = "sweeps bulk bulk_bytes cohorts aged_reclaimed timed_yields pending finalized".split()
SWEEP_FIELDS = "drop_ns retire_ns available_ns dropped retired_pages pool_growth".split()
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


def instrument(base, current, concurrent, thread_clock=False):
    path = base / "src/gc.rs"
    gc = replace(path.read_text(), "fn auto_collect(&mut self) {", "fn run_auto_collect(&mut self) {")
    gc = replace(gc, "            let mut source = DIRTY.get();",
                 "            let dirty_start = Instant::now();\n            let mut source = DIRTY.get();")
    gc = replace(gc, "                source = p.next_dirty.get();\n            }",
                 "                source = p.next_dirty.get();\n            }\n"
                 "            DIRTY_NS.set(DIRTY_NS.get() + dirty_start.elapsed().as_nanos() as u64);")
    inc_path = base / "src/gc/incremental.rs"
    inc = replace(inc_path.read_text(), "            self.start_marking();",
                  "            self.start_marking();\n"
                  "            super::SNAPSHOT_NS.set(start.elapsed().as_nanos() as u64);")
    inc = replace(inc, "        let mut visited = 0;",
                  "        let mut visited = 0;\n        let mut gray_pages = 0u64;")
    inc = replace(inc, "            let _reset = Reset::enter(&SCANNING, true);",
                  "            let prior = visited;\n"
                  "            let _reset = Reset::enter(&SCANNING, true);")
    inc = replace(inc, "                visited += bits.count_ones() as usize;",
                  "                gray_pages += 1;\n                visited += bits.count_ones() as usize;")
    inc = replace(inc, "        }\n        self.metrics.traced_objects =",
                  "            super::GRAY_PAGES.set(gray_pages);\n"
                  "            super::GRAY_SLOTS.set((visited - prior) as u64);\n"
                  "        }\n        self.metrics.traced_objects =")
    inc = replace(inc, "            self.metrics.mark_time += elapsed;",
                  "            super::OLD_NS.set(elapsed.as_nanos() as u64);\n"
                  "            self.metrics.mark_time += elapsed;")
    inc_path.write_text(inc)
    timer = (TOOLS / "profile_entry.rs").read_text()
    if thread_clock:
        timer = timer.replace("[u64; 19]", "[u64; 26]")
        timer = replace(timer, "        let prior = self.metrics.clone();",
                        "        SWEEP_PHASES.set([0; 6]);\n        let prior = self.metrics.clone();")
        timer = replace(timer, "        let entry = [",
                        "        let stages = SWEEP_PHASES.get();\n        let entry = [")
        timer = replace(timer, "        self.run_auto_collect();",
                        "        let cpu_start = thread_ns();\n"
                        "        self.run_auto_collect();\n"
                        "        let cpu = thread_ns() - cpu_start;")
        timer = replace(timer, "        ];\n        ENTRIES.with",
                        "            cpu, stages[0], stages[1], stages[2], stages[3], stages[4], stages[5],\n"
                        "        ];\n        ENTRIES.with")
        timer += "\n" + (TOOLS / "thread_clock.rs").read_text()
        if current:
            sweep = base / "src/gc/sweep.rs"
            source = sweep.read_text()
            at = source.index("    pub(super) fn sweep_step(")
            body = source[at:]
            body = replace(body, "            destroy(p, dead, &mut failure);",
                           "            let start_drop = Instant::now();\n"
                           "            destroy(p, dead, &mut failure);\n"
                           "            super::measure_sweep(0, start_drop, count);")
            body = replace(body, "                self.retire(p);",
                           "                let start_retire = Instant::now();\n"
                           "                self.retire(p);\n"
                           "                super::measure_sweep(1, start_retire, 1);")
            if "self.pools[p.pool].available.push(p);" in body:
                body = replace(body, "                self.pools[p.pool].available.push(p);",
                               "                let list = &mut self.pools[p.pool].available;\n"
                               "                let grew = usize::from(list.len() == list.capacity());\n"
                               "                let start_push = Instant::now();\n"
                               "                list.push(p);\n"
                               "                super::measure_sweep(2, start_push, grew);")
            else:
                body = replace(body, "                self.pools[p.pool].push(p);",
                               "                let start_push = Instant::now();\n"
                               "                self.pools[p.pool].push(p);\n"
                               "                super::measure_sweep(2, start_push, 0);")
            sweep.write_text(source[:at] + body)
        else:
            timer = replace(timer, "fn measure_sweep(", "#[allow(dead_code)]\nfn measure_sweep(")
    if not current:
        for member in ("sweep_slices", "bulk_promotions"):
            timer = replace(timer, f"(m.{member} - prior.{member}) as u64", "0")
        timer = replace(timer, "m.pending_drops as u64", "0")
    path.write_text(gc + "\n" + timer)
    libpath = "src/compat.rs" if (base / "local").exists() else "src/lib.rs"
    with (base / libpath).open("a") as lib:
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
    # Historical commits keep the 0.1 manifest at the repository root.
    legacy = (source / "local/Cargo.toml").is_file()
    for item in (["src", "local"] if legacy else ["src", "ygc_derive", "benches"]):
        shutil.copytree(source / item, dest / item, ignore=shutil.ignore_patterns("target"))
    # local-mark and the shared worker use the same single-slot channel.
    # Older snapshots have no shared crate. Keep their inputs unchanged.
    mailbox = Path("shared/src/mailbox.rs")
    if legacy and (source / mailbox).is_file():
        (dest / mailbox).parent.mkdir(parents=True)
        shutil.copyfile(source / mailbox, dest / mailbox)
    if not legacy:
        for item in ["Cargo.toml", "Cargo.lock"]:
            shutil.copyfile(source / item, dest / item)
    bench = dest / "benchmarks"
    (bench / "tools").mkdir(parents=True)
    for item in ["Cargo.toml", "Cargo.lock", "tools/degree.rs"]:
        shutil.copyfile(ROOT / item, bench / item)
    if not legacy:
        manifest = bench / "Cargo.toml"
        manifest.write_text(replace(manifest.read_text(),
                             'package = "ygc-local", path = "../local"', 'path = ".."'))
        lock = bench / "Cargo.lock"
        lock.write_text(lock.read_text().replace('"ygc-local"', '"ygc"'))
    shutil.copytree(ROOT / "src", bench / "src")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inputs(base):
    h = hashlib.sha256()
    for path in sorted(base.rglob("*")):
        if path.is_file():
            h.update(path.relative_to(base).as_posix().encode() + b"\0")
            h.update(bytes.fromhex(digest(path)))
    return h.hexdigest()


def build_one(src, label, thread_clock=False):
    current = label != "before"
    worker = label == "worker"
    with tempfile.TemporaryDirectory(dir=WORK) as tmp:
        base = Path(tmp)
        copy_inputs(src, base)
        record = dict(source=inputs(base), rustc=subprocess.check_output(
            ["rustc", "-Vv"], cwd=base, text=True).strip(), binaries={})
        if current:
            main = base / "benchmarks/src/main.rs"
            marker = '    if mode != "auto" {'
            prologue = SETTINGS + (WORKER_SETTINGS if worker else "")
            main.write_text(replace(main.read_text(), marker, prologue + marker))
        for probe in ([True] if thread_clock else [False, True]):
            if probe:
                instrument(base, current, worker, thread_clock)
            name = label + ("-thread" if thread_clock else "-probe" if probe else "")
            target = WORK / "target" / label
            features = "new,profile" if probe else "new"
            if worker:
                features += ",ygc/concurrent"
            subprocess.run(["cargo", "build", "--locked", "--release", "--no-default-features",
                            "--features", features, "--bin", "ygc-bench",
                            "--target-dir", target], cwd=base / "benchmarks", check=True)
            shutil.copy2(target / "release/ygc-bench", BIN / name)
            record["binaries"][name] = dict(sha256=digest(BIN / name), features=features,
                                              inputs=inputs(base))
        manifest = label + ("-thread" if thread_clock else "")
        (WORK / (manifest + ".json")).write_text(json.dumps(record, indent=2) + "\n")


def snapshot(path, label, commit, thread_clock):
    if path:
        build_one(Path(path).resolve(), label, thread_clock)
    else:
        with tempfile.TemporaryDirectory(dir=WORK) as tmp:
            archive = subprocess.check_output(["git", "archive", commit, "Cargo.toml", "Cargo.lock",
                                               "src", "ygc_derive", "benches"], cwd=ROOT.parent)
            subprocess.run(["tar", "-xf", "-", "-C", tmp], input=archive, check=True)
            build_one(Path(tmp), label, thread_clock)


def build(args):
    BIN.mkdir(exist_ok=True, parents=True)
    if args.thread_clock:
        assert (platform.system(), platform.machine()) == ("Linux", "x86_64")
    subprocess.run(["cc", "-O2", "-o", BIN / "rss", TOOLS / "rss.c"], check=True)
    if not (args.current_only or args.worker_only):
        snapshot(args.baseline, "before", BEFORE, args.thread_clock)
    if args.pool_control is not None:
        snapshot(args.pool_control, "vector", POOL_CONTROL, args.thread_clock)
    if not args.worker_only:
        build_one(ROOT.parent, "after", args.thread_clock)
    if args.worker or args.worker_only:
        build_one(ROOT.parent, "worker")
    for f in sorted(BIN.iterdir()):
        label = f.stem.removesuffix("-probe").removesuffix("-thread")
        if label in ("before", "after", "worker", "vector", "rss"):
            print(digest(f), f.name)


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
        old, snapshot, dirty, pops, slots = e[-6:-1]
        assert snapshot <= old <= e[2] and old + dirty <= e[2] + e[3]
        assert pops <= slots <= 64 * pops
        if e[0]:
            batch[e[0] - 1] += e[1]
    for field in ("mark_ns", "finalize_ns", "sweep_ns", "minor", "major",
                  "traced", "remembered", "marks", "sweeps", "bulk"):
        assert sum(e[FIELDS.index(field)] for e in events) == m.get(field, 0), field
    assert all(gc <= ns for gc, ns in zip(batch, row["batch_ns"], strict=True))
    assert (events[-1][-1] if events else 0) == m.get("pending", 0)
    row.update(metrics=m, events=events)


def version(engine):
    if engine in ("concurrent", "compiled"):
        return "worker"
    return engine if engine in ("before", "vector") else "after"


def run(cpu, spec, sample, seed, quick, thread_clock=False):
    engine, case, probe = spec
    n, warm = CASES[case]
    if quick:
        n, warm = 65536, 16384
    program = BIN / (version(engine) + ("-thread" if thread_clock else "-probe" if probe else ""))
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
        assert engine in ("before", "after", "compiled", "vector")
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
               cycles=cycles, live=live, rss_kib=parts["RSS"][0], batch_ns=parts["BATCH"],
               cpu_user_us=parts["CPU_US"][0], cpu_sys_us=parts["CPU_US"][1])
    if probe:
        if thread_clock:
            n = len(FIELDS)
            row["event_cpu_ns"] = [e[n] for e in events]
            row["sweep_phases"] = [e[n+1:] for e in events]
            events = [e[:n] for e in events]
        check_probe(parts, events, row)
    return row


def measure(args):
    args.out.mkdir(exist_ok=True, parents=True)
    rng = random.Random(args.seed)
    builds = {}
    for engine in args.engines:
        label = version(engine) + ("-thread" if args.thread_clock else "")
        rec = json.loads((WORK / (label + ".json")).read_text())
        for name, item in rec["binaries"].items():
            assert digest(BIN / name) == item["sha256"], "Rebuild " + name
        builds[label] = rec
    info = dict(cpu=args.cpu, architecture=platform.machine(), system=platform.system(),
                python=platform.python_version(), quick=args.quick, cases=args.cases,
                engines=args.engines, seed=args.seed, reps=args.reps, probes=args.probes,
                batch=512, warmup_rounds=3, builds=builds, rss_sha256=digest(BIN / "rss"))
    if args.thread_clock:
        info["thread_clock"] = True
    (args.out / "manifest.json").write_text(json.dumps(info, indent=2, sort_keys=True) + "\n")
    jobs = [(engine, case, probe) for case in args.cases for engine in args.engines
            for probe in (False, True) if (args.probes if probe else args.reps) > 0]
    for case in args.cases:
        expected(case, 65536 if args.quick else CASES[case][0])
    with gzip.open(args.out / "runs.jsonl.gz", "wt") as out:
        for sample in range(max(args.reps, args.probes)):
            rng.shuffle(jobs)
            for job in jobs:
                if sample < (args.probes if job[2] else args.reps):
                    row = run(args.cpu, job, sample, args.seed, args.quick, args.thread_clock)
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
        peaks.append(max((e[1] for e in r["events"]), default=0))
        batches.append(quantile(ns))
    med = st.median
    def us(v):
        return round(v / 1000, 3)
    def ms(v):
        return round(v / 1e6, 3)
    def metric(field):
        return med(r["metrics"].get(field, 0) for r in group)
    def cost(field):
        i = FIELDS.index(field)
        return med(sum(e[i] for e in r["events"]) for r in group)
    return dict(**key, events=len(pauses), gc_p99_us=us(quantile(pauses)) if pauses else None,
                gc_p999_us=us(quantile(pauses, .999)) if pauses else None,
                gc_max_us=us(max(pauses)) if pauses else None,
                gc_median_max_us=us(med(peaks)), gc_batch_p99_us=us(med(batches)),
                gc_ms=ms(med(sum(e[1] for e in r["events"]) for r in group)),
                mark_ms=ms(metric("mark_ns")), old_ms=ms(cost("old_ns")),
                snapshot_ms=ms(cost("snapshot_ns")), dirty_ms=ms(cost("dirty_ns")),
                gray_pages=cost("gray_pages"), gray_slots=cost("gray_slots"),
                finalize_ms=ms(metric("finalize_ns")),
                sweep_ms=ms(metric("sweep_ns")), traced=metric("traced"),
                remembered=metric("remembered"), minor=metric("minor"), major=metric("major"),
                mark_slices=metric("marks"), sweep_slices=metric("sweeps"),
                bulk=metric("bulk"), cohorts=metric("cohorts"), aged_bytes=metric("aged_reclaimed"),
                yields=metric("timed_yields"), pending_at_end=metric("pending"),
                pending_peak=med(max((e[-1] for e in r["events"]), default=0) for r in group),
                **{k: metric(k) for k in CONCURRENT})


def classify(e):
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
    return label


def stage_summary(key, group):
    kinds = {}
    events = [e[1] for r in group for e in r["events"]]
    if not events:
        return
    p99 = quantile(events)
    for r in group:
        for event in r["events"]:
            e = dict(zip(FIELDS, event, strict=True))
            kinds.setdefault(classify(e), []).append(e)
    for stage, sample in sorted(kinds.items()):
        durations = [e["ns"] for e in sample]
        yield dict(**key, stage=stage, n=len(sample), tail_count=sum(t >= p99 for t in durations),
                   p50_us=quantile(durations, .5)/1000, p99_us=quantile(durations)/1000,
                   max_us=max(durations)/1000, share_pct=round(100 * sum(durations) /
                       sum(e[1] for r in group for e in r["events"]), 2))


def clock_summary(key, group):
    # Deterministic workloads only. Align by ordinal after verifying the
    # phase, batch, reclaimed, traced and other counters at every position.
    counters = [i for i, name in enumerate(FIELDS) if name != "ns" and not name.endswith("_ns")]
    wall, cpu, positions = [], [], []
    for row in group:
        assert len(row["events"]) == len(row["event_cpu_ns"])
        assert all(v >= 0 for v in row["event_cpu_ns"])
        for e, phases in zip(row["events"], row["sweep_phases"], strict=True):
            assert len(phases) == len(SWEEP_FIELDS) and sum(phases[:3]) <= e[4]
            assert not any(phases) or e[FIELDS.index("sweeps")] == 1
        wall.extend(e[1] for e in row["events"])
        cpu.extend(row["event_cpu_ns"])
    if not wall:
        return None, []
    for i, events in enumerate(zip(*(r["events"] for r in group), strict=True)):
        first = events[0]
        assert all(e[j] == first[j] for e in events[1:] for j in counters)
        m = dict(zip(FIELDS, first, strict=True))
        samples = [r["sweep_phases"][i] for r in group]
        assert all(v[3:] == samples[0][3:] for v in samples)
        sub = {k: st.median(v[j] for v in samples) for j, k in enumerate(SWEEP_FIELDS)}
        positions.append(dict(**key, index=i, batch=m["batch"], stage=classify(m),
                              traced=m["traced"], remembered=m["remembered"],
                              reclaimed=m["reclaimed"], wall_us=st.median(e[1] for e in events)/1000,
                              cpu_us=st.median(r["event_cpu_ns"][i] for r in group)/1000, **sub))
    positions.sort(key=lambda r: -r["wall_us"])
    p99 = quantile(wall)
    tail = [c * 2 < w for w, c in zip(wall, cpu, strict=True) if w >= p99]
    longest = wall.index(max(wall))
    summary = dict(**key, events=len(wall), p99_us=p99/1000, cpu_p99_us=quantile(cpu)/1000,
                   tail=len(tail), tail_cpu_below_half=sum(tail), max_us=wall[longest]/1000,
                   cpu_at_max_us=cpu[longest]/1000, max_index=longest % len(positions),
                   slowest_median_us=positions[0]["wall_us"])
    return summary, positions[:10]


def shares(key, group):
    # Per-process ratios avoid using a ratio of medians or letting the
    # single slowest process dominate a phase attribution.
    names = ("mark_ns", "finalize_ns", "sweep_ns", "old_ns", "snapshot_ns", "dirty_ns")
    totals = [sum(e[1] for e in r["events"]) for r in group]
    output = dict(**key, auto_pct=round(st.median(100*t/r["ns"]
                  for r, t in zip(group, totals, strict=True)), 3))
    for name in names:
        i = FIELDS.index(name)
        values = [100*sum(e[i] for e in r["events"])/t
                  for r, t in zip(group, totals, strict=True) if t]
        output[name[:-3] + "_pct"] = round(st.median(values), 3) if values else None
    return output


def clean_summary(key, group):
    # Compute medians before converting units, exactly as in paired.py.
    # With even sample counts, a rounding boundary can otherwise differ.
    def med(f, units):
        return round(st.median(f(r) for r in group) / units, 3)
    return dict(**key, ms=med(lambda r: r["ns"], 1e6),
                ms_with_drain=med(lambda r: r["ns"] + r["drain_ns"], 1e6),
                drain_ms=med(lambda r: r["drain_ns"], 1e6),
                batch_p99_us=med(lambda r: quantile(r["batch_ns"]), 1e3),
                batch_max_us=med(lambda r: max(r["batch_ns"]), 1e3),
                peak_rss_mib=med(lambda r: r["rss_kib"], 1024),
                process_cpu_ms=med(lambda r: r["cpu_user_us"] + r["cpu_sys_us"], 1000))


def check_record(r):
    assert r["checksum"] == expected(r["case"], r["count"])
    assert r["ns"] > 0 and r["rss_kib"] > 0
    assert r["cpu_user_us"] >= 0 and r["cpu_sys_us"] >= 0
    assert len(r["batch_ns"]) * 512 == r["count"]
    assert sum(r["batch_ns"]) <= r["ns"]
    if r["probe"]:
        counters = {"METRICS": METRICS}
        if r["engine"] != "before":
            counters["EXTRA"] = EXTRA
        if version(r["engine"]) == "worker":
            counters["WORKER"] = CONCURRENT
        m = r["metrics"]
        check_probe({k: [m[field] for field in fields] for k, fields in counters.items()},
                    r["events"], r)
        assert m == r["metrics"]


def analyze(args):
    groups = {}
    hashes = {}
    for folder in args.combine or [args.out]:
        todo = None
        if (folder / "manifest.json").exists():
            info = json.loads((folder / "manifest.json").read_text())
            todo = {(c, e, probe, sample)
                    for c in info["cases"] for e in info["engines"] for probe in (False, True)
                    for sample in range(info["probes" if probe else "reps"])}
            for rec in info["builds"].values():
                for name, value in rec["binaries"].items():
                    assert hashes.setdefault(name, value) == value, "Inconsistent build " + name
        with gzip.open(folder / "runs.jsonl.gz", "rt") as f:
            for line in f:
                r = json.loads(line)
                check_record(r)
                key = r["case"], r["engine"], r["probe"]
                if todo is not None:
                    todo.remove((*key, r["sample"]))
                    assert r["seed"] == info["seed"] and r["cpu"] == info["cpu"]
                    size = (65536, 16384) if info["quick"] else CASES[r["case"]]
                    assert (r["count"], r["warm"]) == size
                    assert ("event_cpu_ns" in r) == info.get("thread_clock", False)
                groups.setdefault(key, []).append(r)
        assert not todo, "Missing measurements"
    args.out.mkdir(exist_ok=True, parents=True)
    clean, probes, stages, clocks, recurring, fractions = [], [], [], [], [], []
    for (case, engine, probe), group in sorted(groups.items()):
        assert len({(r["seed"], r["sample"]) for r in group}) == len(group)
        assert len({r["count"] for r in group}) == 1
        key = dict(case=case, engine=engine, runs=len(group))
        if probe:
            if "event_cpu_ns" in group[0]:
                summary, top = clock_summary(key, group)
                if summary:
                    clocks.append(summary)
                    recurring.extend(top)
            fractions.append(shares(key, group))
            probes.append(probe_summary(key, group))
            stages.extend(stage_summary(key, group))
        else:
            clean.append(clean_summary(key, group))
    write(args.out / "shares.csv", fractions)
    write(args.out / "clocks.csv", clocks)
    write(args.out / "recurring.csv", recurring)
    write(args.out / "app.csv", clean)
    write(args.out / "pauses.csv", probes)
    write(args.out / "stages.csv", stages)
    if args.align_pools:
        aligned = list(pool_effect.summarize(groups, FIELDS, SWEEP_FIELDS))
        assert len(aligned) == 2 * len(pool_effect.WATCH)
        write(args.out / "aligned.csv", aligned)
    if args.compare:
        contrasts = [row for pair in args.compare
                     for row in compare(groups, pair, args.bootstrap, quantile)]
        assert contrasts
        write(args.out / "contrasts.csv", contrasts)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["build", "run", "analyze"])
    parser.add_argument("--baseline", type=Path, help="unpacked ygc tree at " + BEFORE)
    parser.add_argument("--current-only", action="store_true")
    parser.add_argument("--thread-clock", action="store_true",
                        help="separate Linux x86-64 dual-clock probes for deterministic revisions")
    parser.add_argument("--pool-control", nargs="?", const="", metavar="PATH",
                        help="also build the Vec-based pool from Git " + POOL_CONTROL + " or a path")
    parser.add_argument("--align-pools", action="store_true",
                        help="check preselected sweep positions in the full pool study")
    parser.add_argument("--worker", action="store_true")
    parser.add_argument("--worker-only", action="store_true")
    parser.add_argument("--cases", nargs="+", choices=CASES, default=list(CASES))
    parser.add_argument("--engines", nargs="+", default=["before", "after"])
    parser.add_argument("--out", type=Path, default=WORK / "results")
    parser.add_argument("--combine", type=Path, nargs="+")
    parser.add_argument("--compare", nargs=2, action="append", metavar=("BASE", "TRIAL"))
    parser.add_argument("--bootstrap", type=int, default=5000)
    parser.add_argument("--cpu", default=str(min(os.sched_getaffinity(0))))
    parser.add_argument("--seed", type=int, default=123028)
    parser.add_argument("--reps", type=int, default=15)
    parser.add_argument("--probes", type=int, default=9)
    parser.add_argument("--quick", action="store_true")
    opt = parser.parse_args()
    if not __debug__:
        parser.error("Keep Python assertions on for all benchmark checks")
    if opt.thread_clock:
        if opt.worker or opt.worker_only or not set(opt.engines) <= {"before", "after", "vector"}:
            parser.error("Use --thread-clock only with the deterministic before/after/vector builds")
        opt.reps = 0
    if opt.reps < 0 or opt.probes < 0 or opt.reps + opt.probes == 0 or opt.bootstrap < 1:
        parser.error("Expected positive total run count and bootstrap count")
    if opt.action == "build":
        build(opt)
    else:
        if opt.action == "run":
            measure(opt)
        analyze(opt)
