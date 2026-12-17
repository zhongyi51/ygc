#!/usr/bin/env python3
"""Build isolated release binaries and optional timing-only instrumentation."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "bin"


def command(*args, cwd=ROOT, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def rust(name, features, cwd=ROOT, locked=True):
    target = ROOT / "target" / ("clean" if locked else "instrumented")
    command("cargo", "build", "--release", "--target-dir", str(target),
            "--locked" if locked else "--offline", "--no-default-features",
            "--features", features, cwd=cwd)
    shutil.copy2(target / "release/ygc-bench", BIN / name)


# The only change to collector code in the profiling build is an entry
# timer with an unwind-safe exit probe. Main runs use pristine sources.
PROBE = """
thread_local! {
    static SAMPLES: std::cell::RefCell<Vec<(bool,u128)>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}
struct PauseTimer(bool, std::time::Instant);
impl Drop for PauseTimer {
    fn drop(&mut self) {
        let took = self.1.elapsed().as_nanos();
        let _ = SAMPLES.try_with(|v| v.borrow_mut().push((self.0, took)));
    }
}
pub fn take_samples() -> Vec<(bool,u128)> {
    SAMPLES.with(|v| std::mem::replace(&mut *v.borrow_mut(), Vec::with_capacity(65536)))
}
"""


def probe_build():
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--locked", "--features", "old"],
        cwd=ROOT))
    upstream = Path(next(pkg["manifest_path"] for pkg in meta["packages"]
                         if pkg["name"] == "gc" and pkg["version"] == "0.5.1")).parent
    # Keep temporary manifests under the workspace so an offline
    # .cargo/config.toml supplied with a vendored archive is inherited.
    (ROOT / "tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ygc-probes-", dir=ROOT / "tmp") as d:
        temp = Path(d)
        bench = temp / "bench"
        shutil.copytree(ROOT / "src", bench / "src")
        (bench / "tools").mkdir()
        shutil.copyfile(ROOT / "tools/degree.rs", bench / "tools/degree.rs")
        shutil.copyfile(ROOT / "Cargo.lock", bench / "Cargo.lock")
        manifest = (ROOT / "Cargo.toml").read_text()
        manifest = manifest.replace('path = "../local"', 'path = "../new/local"').replace(
            'version = "=0.5.1"', 'path = "../old"')
        (bench / "Cargo.toml").write_text(manifest)
        for name, src, marker, kind in [
            ("old", upstream, "fn collect_garbage(st: &mut GcState) {", "true"),
            ("new", ROOT.parent, "fn auto_collect(&mut self) {", "false")
        ]:
            out = temp / name
            shutil.copytree(src / "src", out / "src")
            if name == "new":
                shutil.copytree(src / "local", out / "local", ignore=shutil.ignore_patterns("target"))
            else:
                shutil.copytree(src / "benches", out / "benches")
                shutil.copytree(src / "tests", out / "tests")
                shutil.copyfile(src / "Cargo.toml", out / "Cargo.toml")
            gc = out / "src/gc.rs"
            text = gc.read_text()
            assert text.count(marker) == 1
            if name == "new":
                # Include every allocation-triggered safepoint (even a
                # marking slice) exactly once, including its nested phases.
                extra = """
        let mut timer = PauseTimer(false, std::time::Instant::now());
        let before = self.metrics.major_collections;
        self.auto_collect_timed();
        timer.0 = self.metrics.major_collections != before;
    }
    fn auto_collect_timed(&mut self) {
"""
            else:
                extra = "\nlet _timer = PauseTimer(" + kind + ", std::time::Instant::now());"
            gc.write_text(text.replace(marker, marker + extra) + PROBE)
            libpath = "src/compat.rs" if name == "new" else "src/lib.rs"
            with (out / libpath).open("a") as lib:
                lib.write("\npub use crate::gc::take_samples;\n")
        rust("old-probe", "old,instrumented", bench, False)
        rust("new-probe", "new,profile,instrumented", bench, False)
        rust("fast-probe", "fast,profile,instrumented", bench, False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--rust-only", action="store_true")
    parser.add_argument("--probes", action="store_true")
    parser.add_argument("--probes-only", action="store_true")
    args = parser.parse_args()
    BIN.mkdir(exist_ok=True)
    command("cc", "-O2", "-o", "bin/rss", "tools/rss.c")
    if not args.probes_only:
        for name in ("old", "new", "fast"):
            rust(name, name)
        for name in ("old", "new"):
            rust(name + "-array", name + ",inline-edges")
        rust("by-ref", "by-ref")
        rust("optional", "optional-edges")
        rust("optional-ref", "by-ref,optional-edges")
        if not args.rust_only:
            command("go", "build", "-o", "bin/go", "bench.go")
            command("javac", "-d", "bin", "Bench.java")
            command("node", "--check", "bench.js")
    if args.probes or args.probes_only:
        probe_build()
