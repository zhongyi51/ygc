#!/usr/bin/env python3
"""Stress each singleton-runtime test in a fresh process with a deadlock timeout."""

import argparse
import collections
import json
import random
import re
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TESTS = (
    "publication",
    "race",
    "pacing",
    "pressure",
    "overlap",
    "sliced",
    "tokio",
    "once",
    "guard",
    "unwind",
    "wake",
)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--rounds", type=int, default=30)
    args = p.parse_args()
    if args.rounds < 1:
        p.error("--rounds must be positive")
    result = subprocess.check_output(
        [
            "cargo",
            "test",
            "--locked",
            "--release",
            "--all-features",
            "--no-run",
            "--tests",
            "--message-format=json",
        ],
        cwd=ROOT,
        text=True,
    )
    tests = {}
    for row in map(json.loads, result.splitlines()):
        if row["reason"] == "compiler-artifact" and row["target"]["name"] in TESTS and row["executable"]:
            tests[row["target"]["name"]] = row["executable"]
    assert set(tests) == set(TESTS)
    rng = random.Random(47521)
    elapsed = collections.defaultdict(list)
    for i in range(args.rounds):
        cases = list(TESTS)
        rng.shuffle(cases)
        for test in cases:
            start = time.monotonic()
            output = subprocess.run([tests[test]], cwd=ROOT, text=True, capture_output=True, timeout=45)
            if output.returncode or not re.search(r"^test result: ok\. [1-9]\d* passed;", output.stdout, re.M):
                raise RuntimeError((i, test, output.returncode, output.stdout, output.stderr))
            elapsed[test].append(time.monotonic() - start)
        if not (i + 1) % 5:
            print("round", i + 1, "ok", flush=True)
    for test, times in sorted(elapsed.items()):
        print(test, len(times), "passes, max %.3f seconds" % max(times))


if __name__ == "__main__":
    main()
