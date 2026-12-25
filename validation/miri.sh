#!/bin/sh
# Run under a nightly toolchain with the miri and rust-src components.
set -eu
cd "$(dirname "$0")/.."
export MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-symbolic-alignment-check"
for model in "" "-Zmiri-tree-borrows"; do
    MIRIFLAGS="$MIRIFLAGS $model" cargo miri test --locked --features serde,profile --tests
    MIRIFLAGS="$MIRIFLAGS $model" cargo miri test --locked --features concurrent,serde --tests
    # local-mark uses parking_lot_core's integer-tagged waiting queue.
    # Retain strict checks on the same heap without the worker.
    MIRIFLAGS="$MIRIFLAGS $model" cargo miri test --locked --manifest-path local/Cargo.toml --workspace --features "derive serde profile unstable-config nightly"
    if [ -z "$model" ]; then
        MIRIFLAGS="-Zmiri-symbolic-alignment-check" cargo miri test --locked --manifest-path local/Cargo.toml --workspace --all-features
        MIRIFLAGS="" shared/tools/sanitizers.sh miri
    else
        MIRIFLAGS="" shared/tools/sanitizers.sh tree
    fi
done
cargo miri test --locked --example interpreter --features derive,profile
cargo miri test --locked --example interpreter --features concurrent
cargo miri test --locked --manifest-path local/Cargo.toml --features "derive serde profile unstable-config" --test generations --test from_box --test from_raw
