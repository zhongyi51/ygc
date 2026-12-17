#!/usr/bin/env python3
"""Regenerate the published tables from unpacked raw samples, without compiling Rust."""

import argparse
import gzip
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"
SUITES = {
    "primary": [],
    "repeat": ["tokio", "share", "fixed"],
    "current": ["tokio", "share", "fixed", "service", "isolation"],
    "arrivals": ["arrivals"],
    "flow": ["flow"],
    "large": ["large"],
    "layout": ["layout"],
}
OTHER = ("steady", "retention", "pc", "memcheck", "callgrind")


def run(tool, *args):
    subprocess.run([sys.executable, ROOT / "tools" / f"{tool}.py", *args], cwd=ROOT, check=True)


def compare(source, rebuilt):
    def content(path):
        data = path.read_bytes()
        return gzip.decompress(data) if path.suffix == ".gz" else data

    if content(source) != content(rebuilt):
        raise ValueError(f"Replay differs from {source}")


def replay(name, raw, out):
    folder = raw / name
    if not folder.is_dir():
        raise FileNotFoundError(folder)
    ref = RESULTS / name
    if name in SUITES:
        if name == "primary":
            ref = RESULTS
            run("analyze", folder, "--published", "--out", out)
            run("audit", out, "--phases", out / "phases.csv")
            compare(folder / "environment.txt", ref / "environment.txt")
            run("report", out, out / "report.html")
            compare(ROOT / "docs/performance.html", out / "report.html")
        elif name in ("repeat", "current"):
            flags = ["--current"] if name == "current" else []
            run("replicate", folder, "--reference", RESULTS, "--analyze", "--out", out, *flags)
        elif name in ("arrivals", "flow"):
            flags = ["--flow"] if name == "flow" else []
            run("arrivals", folder, "--analyze", "--results", out, *flags)
        else:
            flags = ["--layouts"] if name == "layout" else []
            run("large", folder, "--analyze", "--results", out, *flags)
        groups = ["--suites", *SUITES[name]] if SUITES[name] else []
        run("tails", folder, "--out", out / "tails.csv", *groups)
    elif name == "steady":
        for csv in (RESULTS / name).glob("*.csv"):
            if csv.name != "summary.csv":
                shutil.copyfile(folder / csv.name, out / csv.name)
        run("steady", out, "--analyze", "--cpus", "1-4", "--engines", "paced-slice", "budget", "dual")
    elif name == "retention":
        run("retention", folder, "--analyze", "--cpus", "1-4", "--results", out)
    else:
        ref = RESULTS / "profile"
        if name == "pc":
            if not (folder / "symbols.jsonl.gz").is_file():
                raise FileNotFoundError(folder / "symbols.jsonl.gz")
            run("sample", folder, "--analyze", "--cpus", "1-4", "--results", out)
        else:
            options = ["--memcheck"] if name == "memcheck" else ["--prototype", "fbc491e"]
            run("profile", folder, "--analyze", "--results", out, *options)
    files = [path for path in out.iterdir() if path.name != "report.html"]
    assert files
    for rebuilt in sorted(files):
        compare(ref / rebuilt.name, rebuilt)
    print("verified", name, len(files), "tables and process files", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("raw", type=Path, help="common directory containing the unpacked studies")
    choices = [*SUITES, *OTHER]
    parser.add_argument("--studies", nargs="+", choices=choices)
    args = parser.parse_args()
    assert __debug__, "run Python with assertions enabled"
    for study in args.studies or choices:
        if study == "callgrind" and not args.studies and not shutil.which("callgrind_annotate"):
            print("skipped callgrind (requires callgrind_annotate)")
            continue
        with TemporaryDirectory() as dest:
            replay(study, args.raw.resolve(), Path(dest))


if __name__ == "__main__":
    main()
