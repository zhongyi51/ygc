#!/usr/bin/env python3
"""Linux/x86-64 user-space PC sampling for the lab. No sampling in official timings."""

import argparse
import gzip
import json
import re
import subprocess
from collections import Counter, defaultdict
from pathlib import Path

from analyze import write_table
from measure import BIN, ROOT, Job, M, cmd, environment, parse, verify

RUNS = [4421, 5087, 6121, 4903, 5501, 7213, 5849]
TRIALS = (
    ("vm", 8 * M),
    ("vm-borrow", 16 * M),
    ("vm-send", 16 * M),
    ("vm-once", 8 * M),
    ("graph", 2 * M),
    ("graph-hot", 2 * M),
    ("graph-hot-inline", 2 * M),
    ("hub", 2 * M),
    ("hub-frozen", 4 * M),
)
PC_RE = re.compile(r"^0x[0-9a-f]+$")
RUSTC = re.compile(r".*/rustc/[a-f0-9]+/library/")


def run(args, **opts):
    return subprocess.run(args, text=True, cwd=ROOT, check=True, **opts)


def build(out):
    obj = out / "pc.o"
    binary = out / "pc_shared"
    run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-std=c11", "-fPIC", "-c", "tools/pc.c", "-o", obj])
    run(
        [
            "cargo",
            "rustc",
            "--manifest-path",
            "lab/Cargo.toml",
            "--release",
            "--locked",
            "--no-default-features",
            "--features",
            "shared,sampler",
            "--",
            "-Clink-arg=" + str(obj),
            "-Clink-arg=-ldl",
            "-Clink-arg=-lrt",
        ]
    )
    run(["cp", BIN.parent / "release/ygc-lab", binary])
    assert "pie executable" in run(["file", binary], capture_output=True).stdout.lower()
    return binary


def experiment(binary, cpus, name, n, us):
    job = Job("profile", name, "paced-slice", "multi", 3, 16, n, 128, M // 4)
    command = cmd(job, cpus)
    command[4] = binary
    output = run(
        command, env=dict(environment(job), YGC_SAMPLE_US=str(us)), capture_output=True, timeout=120
    ).stdout
    row = parse(job, output)
    verify(row)
    threads = {}
    for line in output.splitlines():
        if line.startswith("THREAD "):
            _, tid, role, cpu, total, missed = line.split()
            role = {"pc_shared": "main", "tokio-rt-worker": "tokio", "ygc-collector": "collector"}[role]
            threads[tid] = {
                "role": role,
                "cpu_ns": int(cpu),
                "total": int(total),
                "missed": int(missed),
                "pcs": [],
            }
        elif line.startswith("PC "):
            _, tid, module, addr = line.split()
            threads[tid]["pcs"].append([module, int(addr, 16)])
    assert Counter(t["role"] for t in threads.values()) == {"main": 1, "tokio": 3, "collector": 1}
    assert all(len(t["pcs"]) == t["total"] for t in threads.values())
    thread_cpu = sum(t["cpu_ns"] for t in threads.values())
    assert abs(row["cpu_ns"] - thread_cpu) < row["cpu_ns"] * 0.05, (thread_cpu, row["cpu_ns"])
    return dict(
        case=name,
        interval=us,
        count=n,
        checksum=row["checksum"],
        cpus=cpus,
        reclaimed=row["reclaimed"],
        cpu_ns=row["cpu_ns"],
        threads=list(threads.values()),
    )


def debug_file(module, binary, debug):
    if module == "pc_shared":
        return binary
    if module not in ("libc.so.6", "libm.so.6", "libgcc_s.so.1", "ld-linux-x86-64.so.2"):
        return None
    lib = Path("/usr/lib/x86_64-linux-gnu") / module
    if not lib.is_file():
        return None
    ident = re.search(r"Build ID: ([0-9a-f]+)", run(["readelf", "-n", lib], capture_output=True).stdout)
    if ident:
        value = ident[1]
        for folder in (debug, Path("/usr/lib/debug")):
            if folder:
                full = folder / ".build-id" / value[:2] / (value[2:] + ".debug")
                if full.exists():
                    return full
    return lib


def resolve(rows, binary, debug):
    unique = defaultdict(set)
    for row in rows:
        for t in row["threads"]:
            for module, pc in t["pcs"]:
                unique[module].add(pc)
    locations = defaultdict(list)
    for module, pcs in unique.items():
        elf = debug_file(module, binary, debug)
        if not elf:
            continue
        output = run(
            ["addr2line", "-f", "-C", "-a", "-i", "-e", elf],
            input="".join(f"0x{x:x}\n" for x in sorted(pcs)),
            capture_output=True,
        )
        lines = iter(output.stdout.splitlines())
        for line in lines:
            if PC_RE.match(line):
                addr = int(line, 16)
                continue
            source = next(lines)
            source = RUSTC.sub("std/", source.replace(str(ROOT) + "/", ""))
            locations[module, addr].append((line, source))
    return locations


def write_symbols(path, locations):
    """Save the inline expansion so an offline reanalysis needs no host-specific ELF."""
    with gzip.open(path, "wt", compresslevel=7) as f:
        for (module, addr), frames in sorted(locations.items()):
            f.write(json.dumps([module, addr, frames], separators=(",", ":")) + "\n")


def read_symbols(path):
    with gzip.open(path, "rt") as data:
        return defaultdict(
            list, (((module, addr), frames) for module, addr, frames in map(json.loads, data))
        )


def bucket(module, frames):
    # A multi-frame regex must not match unrelated types across frames.
    text = "\n".join(f for f, _ in frames)
    if module == "libc.so.6":
        if re.search(r"malloc|free|calloc|tcache|arena|realloc|alloc_chunk", text):
            return "libc allocator"
        if "mem" in text:
            return "libc copies"
        return "other libc"
    if module != "pc_shared":
        return "other module"
    # First matching context wins. These are exclusive samples, not stacks.
    for pattern, label in (
        (
            r"ygc_shared::raw::Gc<.*>::(clone|drop)|ygc_shared::raw::Gc<.*> as (?:core::clone::Clone|core::ops::drop::Drop)>::",
            "handle clone/drop",
        ),
        (r"ygc_shared::pool::", "page management"),
        (r"ygc_shared::cell::|::rwlock::", "cell and lock"),
        (
            r"ygc_shared::runtime::publish::(publish|Shard::push|Shard::rollover)|ygc_shared::raw::Gc<.*>::allocate",
            "publication",
        ),
        (r"ygc_shared::raw::(?:Record<.*>::payload|Gc<.*>::as_ptr|Gc<.* as .*?Deref>::)", "handle read"),
        (r"::sync::once(?:_lock)?::", "once initialization/read"),
        (
            r"ygc_shared::collector::|ygc_shared::trace::|ygc_shared::raw::|ygc_shared::runtime::Runtime::collect",
            "other collector",
        ),
        (r"ygc_shared::runtime::", "other runtime"),
        (r"ygc_lab::work::execute", "bytecode"),
        (r"ygc_lab::work::", "other application"),
        (r"tokio::", "tokio"),
    ):
        if re.search(pattern, text):
            return label
    return "other code"


def summarize(rows, locations, destination):
    counts = Counter()
    roles = Counter()
    elapsed = Counter()
    overruns = Counter()
    sites = Counter()
    for row in rows:
        case = row["case"]
        for thread in row["threads"]:
            role = thread["role"]
            elapsed[case, role] += thread["cpu_ns"]
            overruns[case, role] += thread["missed"]
            for module, addr in thread["pcs"]:
                frames = locations[module, addr]
                label = bucket(module, frames)
                counts[case, role, label] += 1
                roles[case, role] += 1
                first = next(
                    (
                        (name, source)
                        for name, source in frames
                        if "ygc_shared::" in name or "ygc_lab::" in name
                    ),
                    frames[0] if frames else (module, "unknown"),
                )
                sites[(case, role, *first)] += 1
    totals = Counter()
    for (case, role), ns in elapsed.items():
        totals[case] += ns
    write_table(
        destination / "threads.csv",
        (
            dict(
                case=c,
                role=r,
                thread_cpu_ms=ns / 1e6,
                thread_pct=100 * ns / totals[c],
                samples=roles[c, r],
                overruns=overruns[c, r],
            )
            for (c, r), ns in sorted(elapsed.items())
        ),
    )
    write_table(
        destination / "hotspots.csv",
        (
            dict(case=c, role=r, category=k, samples=n, pct_in_role=100 * n / roles[c, r])
            for (c, r, k), n in counts.most_common()
        ),
    )
    write_table(
        destination / "sites.csv",
        (
            dict(case=c, role=r, site=k, source=src, samples=n, pct_in_role=100 * n / roles[c, r])
            for (c, r, k, src), n in sites.most_common()
            if n > 1
        ),
    )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("out", type=Path)
    p.add_argument("--cpus", required=True)
    p.add_argument("--results", type=Path)
    p.add_argument("--cases", nargs="+")
    p.add_argument("--runs", type=int, default=5, choices=range(1, len(RUNS) + 1))
    p.add_argument("--debug", type=Path, help="optional separate debuginfo root, containing .build-id/")
    p.add_argument("--analyze", action="store_true")
    p.add_argument(
        "--resymbolize", action="store_true", help="replace cached DWARF data using the matching binary"
    )
    args = p.parse_args()
    assert __debug__
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    dest = args.results or out
    dest.mkdir(parents=True, exist_ok=True)
    raw = out / "samples.jsonl.gz"
    binary = out / "pc_shared"
    if not args.analyze:
        binary = build(out)
        with gzip.open(raw, "wt") as data:
            for name, n in TRIALS:
                if args.cases and name not in args.cases:
                    continue
                for period in RUNS[: args.runs]:
                    row = experiment(binary, args.cpus, name, n, period)
                    print(
                        name,
                        period,
                        "us",
                        sum(t["total"] for t in row["threads"]),
                        "samples",
                        flush=True,
                    )
                    data.write(json.dumps(row, separators=(",", ":")) + "\n")
                    data.flush()
    with gzip.open(raw, "rt") as data:
        rows = list(map(json.loads, data))
    symbols = out / "symbols.jsonl.gz"
    if args.analyze and symbols.is_file() and not args.resymbolize:
        locations = read_symbols(symbols)
    else:
        locations = resolve(rows, binary, args.debug)
        write_symbols(symbols, locations)
    summarize(rows, locations, dest)


if __name__ == "__main__":
    main()
