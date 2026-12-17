#!/usr/bin/env python3
"""Build and run the README as a Rust 2024 consumer with the old gc import name."""

import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
README = (ROOT / "README.md").read_text()


def block(language):
    return README.split("```" + language + "\n", 1)[1].split("\n```", 1)[0] + "\n"


(ROOT / "tmp").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=ROOT / "tmp") as temp:
    root = Path(temp)
    deps = block("toml")
    path = 'path = "../ygc/shared"'
    assert deps.count(path) == 1
    manifest = """
[package]
name = "gc-renamed-consumer"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]
"""
    (root / "Cargo.toml").write_text(manifest + deps.replace(path, 'path = "../.."'))
    (root / "src").mkdir()
    (root / "src/main.rs").write_text(block("rust"))
    env = dict(os.environ)
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    subprocess.run(["cargo", "run", "--offline"], cwd=root, env=env, check=True)
