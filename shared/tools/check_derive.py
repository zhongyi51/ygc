#!/usr/bin/env python3
"""Type-check both permitted and rejected layouts, including exact diagnostics."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parents[1]
out = subprocess.check_output(
    ["cargo", "build", "--locked", "--message-format=json", "--lib"], cwd=root, text=True
)
lib = next(
    Path(f)
    for event in map(json.loads, out.splitlines())
    if event["reason"] == "compiler-artifact" and event["target"]["name"] == "ygc_shared"
    for f in event["filenames"]
    if f.endswith(".rlib")
)
with tempfile.TemporaryDirectory() as target:
    for flags, required in (
        ((), set()),
        (("shadow_core",), set()),
        (("facade",), set()),
        (("with_drop", "leaf"), set()),
        (("with_drop",), {"E0119", "E0509"}),
        (("with_drop", "shadow_core"), {"E0119", "E0509"}),
        (("with_drop", "facade"), {"E0509"}),
    ):
        argv = [
            "rustc",
            "--edition=2021",
            "--error-format=json",
            "--emit=metadata",
            "--out-dir",
            target,
            "-L",
            "dependency=" + str(lib.parent / "deps"),
            "--extern",
            "ygc_shared=" + str(lib),
            "tests/ui/drop_policy.rs",
        ]
        for flag in flags:
            argv += ["--cfg", flag]
        result = subprocess.run(
            argv,
            cwd=root,
            env=dict(os.environ, CARGO_MANIFEST_DIR=str(root)),
            text=True,
            capture_output=True,
        )
        codes = [
            event["code"]["code"]
            for event in map(json.loads, result.stderr.splitlines())
            if event.get("code") and event["level"] == "error"
        ]
        if (
            bool(result.returncode) != bool(required)
            or set(codes) != required
            or any(codes.count(c) != 2 for c in required)
        ):
            raise RuntimeError((flags, required, codes, result.stderr[:2000]))
        print(" ".join(flags) or "normal", sorted(required) or "pass")
