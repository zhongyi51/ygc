#!/usr/bin/env python3
"""Reproducible binaries and isolated experimental overlays (Linux, git, Rust 1.89)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from overlay import HERE, TOKIO, apply

ROOT = HERE.parents[1]
DEFAULT = ROOT / "target/ownership"
BASE = "30343e5a02c85bac10146b0da6886ba8bf40777e"
PARKING = "d45ba23d03243ce8226a1509e750952f89e6137a"
STOCK = ("base", "parking", "core")
NAMES = (*STOCK, "escape", *TOKIO)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def execute(args, cwd=ROOT, **kwargs):
    return subprocess.run(args, cwd=cwd, check=True, **kwargs)


def output(args):
    return execute(args, stdout=subprocess.PIPE, text=True).stdout.strip()


def compile_variant(work, rev, name, sampler, cached=None):
    sha = output(["git", "rev-parse", "--verify", f"{rev}^{{commit}}"])
    binaries = work / "bin"
    record = dict(revision=sha, binaries={})
    with tempfile.TemporaryDirectory(prefix=f"{name}-", dir=work) as exported:
        tree = Path(exported)
        # Cargo can treat two revisions with identical relative workspace
        # paths as fresh when git archive preserves old source timestamps.
        # Never share a target directory across different experiments.
        target = tree / "target"
        archive = execute(["git", "archive", sha, "Cargo.toml", "Cargo.lock", "src", "local",
                           "shared", "benches", "examples", "README.md"], stdout=subprocess.PIPE)
        execute(["tar", "-xf", "-"], cwd=tree, input=archive.stdout)
        apply(tree, name)
        lab = tree / "shared/lab"
        if name in STOCK:
            (lab / "examples").mkdir(exist_ok=True)
            shutil.copyfile(HERE / "sharing.rs", lab / "examples/sharing.rs")
        h = hashlib.sha256()
        for p in sorted(tree.rglob("*")):
            if p.is_file() and (p.name in ("Cargo.toml", "Cargo.lock") or p.suffix == ".rs"):
                h.update(p.relative_to(tree).as_posix().encode() + b"\0")
                h.update(bytes.fromhex(digest(p)))
        record["rust_inputs"] = h.hexdigest()
        if (cached and cached.get("revision") == sha and
                cached.get("rust_inputs") == record["rust_inputs"] and
                all((binaries / file).is_file() and digest(binaries / file) == value
                    for file, value in cached["binaries"].items())):
            print("Reusing verified artifacts for", name, flush=True)
            return cached

        def save(artifact, kind):
            file = binaries / f"{kind}-{name}"
            shutil.copy2(artifact, file)
            record["binaries"][file.name] = digest(file)

        def cargo(*args, cwd=lab):
            execute(["cargo", *args], cwd=cwd, env=dict(os.environ, CARGO_TARGET_DIR=str(target)))

        common = ["--release", "--locked", "--no-default-features", "--features", "facade,shared"]
        cargo("build", *common, "--bin", "ygc-lab")
        save(target / "release/ygc-lab", "lab")
        if name in ("core", *TOKIO):
            cargo("build", *common, "--example", "convoy")
            save(target / "release/examples/convoy", "convoy")
            sizes = output([binaries / f"convoy-{name}", "0"]).split()
            keys = ("handle", "empty_cell", "optional_edge", "vec_cell", "once_edge",
                    "frame_bytes", "node_bytes", "frame_edge_drop_only")
            record["layout"] = dict(zip(keys, map(int, sizes), strict=True))
        if name in STOCK:
            cargo("build", *common, "--example", "sharing")
            save(target / "release/examples/sharing", "sharing")
            # No optional Tokio support in these two additional controls.
            cargo("build", "--release", "--locked", "--example", "direct", "--no-default-features",
                  "--features", "facade,api/concurrent")
            save(target / "release/examples/direct", "direct")
            stream = execute(["cargo", "build", "--locked", "--release", "--bench", "operations",
                              "--features", "concurrent", "--message-format", "json-render-diagnostics"],
                             cwd=tree, env=dict(os.environ, CARGO_TARGET_DIR=str(target)),
                             text=True, stdout=subprocess.PIPE)
            (ops,) = [r["executable"] for r in map(json.loads, stream.stdout.splitlines())
                      if r.get("executable") and r["target"]["name"] == "operations"]
            save(ops, "ops")
        if sampler and name in ("parking", "core", "both", "escape"):
            obj = work / "pc.o"
            execute(["cc", "-O2", "-std=c11", "-fPIC", "-c", ROOT / "shared/tools/pc.c", "-o", obj])
            cargo("rustc", *common, "--features", "sampler", "--bin", "ygc-lab", "--",
                  f"-Clink-arg={obj}", "-Clink-arg=-ldl", "-Clink-arg=-lrt")
            save(target / "release/ygc-lab", "sample")
    return record


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--work", default=DEFAULT, type=Path)
    ap.add_argument("--rev", default="HEAD", help="optimization commit to export")
    ap.add_argument("--sampler", action="store_true", help="also build x86-64 thread CPU samplers")
    ap.add_argument("--resume", action="store_true", help="reuse previously verified binaries")
    ap.add_argument("--only", nargs="+", choices=NAMES, default=NAMES)
    opt = ap.parse_args()
    work = opt.work.resolve()
    (work / "bin").mkdir(parents=True, exist_ok=True)
    rss = work / "bin/rss"
    execute(["cc", "-O2", ROOT / "benchmarks/tools/rss.c", "-o", rss])
    rev = output(["git", "rev-parse", "--verify", f"{opt.rev}^{{commit}}"])
    info = work / "build.json"
    summary = dict(rustc=output(["rustc", "-Vv"]), cargo=output(["cargo", "-V"]),
                   rss=digest(rss), sampler=opt.sampler, pc=digest(ROOT / "shared/tools/pc.c"),
                   builder=digest(HERE / "build.py"), rustflags=os.environ.get("RUSTFLAGS", ""))
    cache = {}
    if opt.resume and info.is_file():
        last = json.loads(info.read_text())
        if all(last.get(k) == v for k, v in summary.items()):
            cache = last["variants"]
    summary["variants"] = {}
    for name in opt.only:
        print("Building", name, flush=True)
        ref = {"base": BASE, "parking": PARKING}.get(name, rev)
        summary["variants"][name] = compile_variant(work, ref, name, opt.sampler, cache.get(name))
        # Detect accidental artifact reuse before any timings start.
        for key, value in summary["variants"][name]["binaries"].items():
            if any(value in other["binaries"].values() for v, other in summary["variants"].items()
                   if v != name):
                raise ValueError(f"{key} unexpectedly duplicates another variant")
        tmp = info.with_suffix(".partial")
        tmp.write_text(json.dumps(summary, indent=2) + "\n")
        tmp.replace(info)


if __name__ == "__main__":
    main()
