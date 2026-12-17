#!/usr/bin/env python3
"""Exercise the published gc 0.5.1 test files unchanged through a Cargo alias."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
os.chdir(root)
parser = argparse.ArgumentParser()
parser.add_argument("--nightly", action="store_true")
args = parser.parse_args()
metadata = json.loads(subprocess.check_output([
    "cargo", "metadata", "--manifest-path", "benchmarks/Cargo.toml", "--format-version", "1",
    "--locked", "--features", "old",
]))
base = Path(next(p["manifest_path"] for p in metadata["packages"]
                 if p["name"] == "gc" and p["version"] == "0.5.1")).parent
subprocess.run(["cargo", "fetch", "--locked", "--manifest-path", "local/Cargo.toml"], check=True)
(root / "target").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(prefix="ygc-compat-", dir=root / "target") as tmp:
    work = Path(tmp)
    shutil.copytree(base / "tests", work / "tests")
    files = sorted((work / "tests").glob("*.rs"))
    assert len(files) == 14
    assert all(p.read_bytes() == (base / "tests" / p.name).read_bytes() for p in files)
    shutil.copyfile("local/Cargo.lock", work / "Cargo.lock")
    (work / "Cargo.toml").write_text(f"""
[package]
name = "client-of-gc"
version = "0.0.0"
edition = "2018"
publish = false

[workspace]

[features]
serde = ["gc/serde"]
nightly = ["gc/nightly"]
unstable-config = ["gc/unstable-config"]
unstable-stats = ["gc/unstable-stats"]

[dependencies]
gc = {{ package = "ygc-local", path = {json.dumps(str(root / "local"))}, features = ["derive"] }}
serde_json = "1"
""")
    options = ["--all-features"] if args.nightly else ["--features", "serde unstable-config unstable-stats"]
    subprocess.run(["cargo", "test", "--offline", "--tests", "--target-dir",
                    str(root / "target" / "compatibility"), *options], cwd=work, check=True)
