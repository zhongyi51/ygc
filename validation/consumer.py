#!/usr/bin/env python3
"""Validate an ordinary downstream crate, feature unification and rejected APIs."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target"
ENV = dict(os.environ)
ENV.setdefault("CARGO_TARGET_DIR", str(TARGET))


def cargo(*args, cwd=ROOT):
    return subprocess.run(
        ["cargo", *args], cwd=cwd, capture_output=True, env=ENV, text=True, check=False
    )


def require_ok(result):
    if result.returncode:
        raise RuntimeError(result.stderr + result.stdout[-3000:])
    return result.stdout


def dependency_check():
    for mode, expected in (
        ("", set()),
        ("derive", {"ygc-shared-derive"}),
        ("concurrent", {"ygc-shared"}),
        ("tokio", {"ygc-shared", "tokio", "pin-project-lite"}),
    ):
        tree = require_ok(cargo(
            "tree", "--locked", "--no-default-features", "--features", mode,
            "--edges", "normal", "--prefix", "none", "--format", "{p}",
        ))
        names = {line.split()[0] for line in tree.splitlines()}
        assert expected | {"ygc"} <= names, (mode, tree)
        if mode in ("", "derive"):
            assert names.isdisjoint({"ygc-shared", "tokio", "parking_lot"}), tree
        if mode == "":
            assert names == {"ygc"}, tree
        if mode == "concurrent":
            # Only parking_lot may be added by the shared runtime. Its own
            # transitive dependencies differ across supported platforms.
            direct = require_ok(cargo(
                "tree", "--locked", "--no-default-features", "--features", mode,
                "--edges", "normal", "--prefix", "none", "--format", "{p}", "--depth", "2",
            ))
            assert {line.split()[0] for line in direct.splitlines()} == {
                "ygc", "ygc-shared", "parking_lot"
            }, direct
            assert names.isdisjoint({"tokio", "serde", "ygc-shared-derive"}), tree
        if mode == "tokio":
            assert "ygc-shared-derive" not in names, tree


def check_client(tmp):
    # The application deliberately has no feature named concurrent. Cargo
    # also activates the standalone shared crate's own derive macro.
    (tmp / "Cargo.toml").write_text("""
[package]
name = "consumer"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[features]
multi = ["gc/concurrent"]

[dependencies]
gc = { package = "ygc", path = "../.." }
""")
    (tmp / "src").mkdir()
    main = tmp / "src/main.rs"
    blocks = (ROOT / "README.md").read_text().split("```rust\n")
    program, thread_local = [block.split("\n```", 1)[0] for block in blocks[1:3]]
    main.write_text(thread_local)
    require_ok(cargo("run", "--offline", cwd=tmp))
    # The README also has to build with just one renamed dependency.
    main.write_text("#![deny(warnings)]\n" + program)
    for mode in ("", "multi"):
        require_ok(cargo("run", "--offline", "--features", mode, cwd=tmp))

    with (tmp / "Cargo.toml").open("a") as manifest:
        manifest.write('other = { package = "ygc-shared", path = "../../shared" }\n')
    for mode in ("", "multi"):
        main.write_text(program + """
#[derive(other::Trace)]
struct Standalone(other::Gc<u8>);
const _: () = assert!(gc::CONCURRENT == cfg!(feature = "multi"));
""")
        require_ok(cargo("run", "--offline", "--features", mode, cwd=tmp))
        rejected = [
            ("use gc::Finalize;", {"E0432"}),
            ("struct Forged; impl gc::Trace for Forged {}", {"E0277"}),
            ("#[derive(gc::Trace)] struct Managed(gc::Gc<u32>);"
             "impl Drop for Managed { fn drop(&mut self) {} }", {"E0119", "E0509"}),
            ("#[derive(gc::Trace)] struct Bad(std::sync::Mutex<gc::Gc<u8>>);", {"E0277"}),
            ("#[derive(gc::Trace)] struct Alias(std::rc::Rc<gc::Gc<u8>>);", {"E0277"}),
            ("#[derive(gc::Trace)] struct Alias(std::cell::RefCell<Option<gc::Gc<u8>>>);", {"E0277"}),
        ]
        if mode:
            rejected.extend([
                ("fn bad(c: gc::Config) { let _ = c.pace_bytes; }", {"E0609"}),
                ("fn bad(s: gc::Stats) { let _ = s.paced; }", {"E0609"}),
                ("fn bad() { gc::Gc::new(gc::Leaf(std::rc::Rc::new(1))); }", {"E0277"}),
                ("fn bad() { gc::Gc::new(gc::Leaf(std::cell::Cell::new(1))); }", {"E0277"}),
            ])
        else:
            for bound in ("Send", "Sync"):
                rejected.append((
                    f"fn bad() {{ fn check<T: {bound}>() {{}} check::<gc::Gc<u8>>(); }}", {"E0277"}
                ))
        for code, wanted in rejected:
            main.write_text(code + "\nfn main() {}\n")
            result = cargo("check", "--offline", "--features", mode, "--message-format=json", cwd=tmp)
            errors = [
                event["message"] for event in map(json.loads, result.stdout.splitlines())
                if event["reason"] == "compiler-message" and event["message"]["level"] == "error"
            ]
            actual = {e["code"]["code"] for e in errors if e.get("code")}
            assert result.returncode and wanted <= actual, (mode, code, actual, errors, result.stderr)
        print(f"Validated README and {len(rejected)} rejection cases ({mode or 'local'}).")


if __name__ == "__main__":
    dependency_check()
    TARGET.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ygc-client-", dir=TARGET) as work:
        check_client(Path(work))
