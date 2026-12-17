#!/bin/sh
# Run under a nightly toolchain with the miri and rust-src components.
set -eu
cd "$(dirname "$0")/.."
export MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-symbolic-alignment-check"
cargo miri test --locked --workspace --all-features
cargo miri test --locked --example interpreter --features "derive profile"
cargo miri test --locked --features "derive serde profile unstable-config" --test generations --test from_box --test from_raw
MIRIFLAGS="$MIRIFLAGS -Zmiri-tree-borrows" cargo miri test --locked --workspace --all-features
