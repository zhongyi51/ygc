#!/bin/sh
# Run under a nightly toolchain with the miri and rust-src components.
set -eu
cd "$(dirname "$0")/.."
export MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-symbolic-alignment-check"
for model in "" "-Zmiri-tree-borrows"; do
    MIRIFLAGS="$MIRIFLAGS $model" cargo miri test --locked --features serde,profile --tests
    MIRIFLAGS="$MIRIFLAGS $model" cargo miri test --locked --features concurrent,serde --tests
    if [ -z "$model" ]; then
        MIRIFLAGS="" shared/tools/sanitizers.sh miri
    else
        MIRIFLAGS="" shared/tools/sanitizers.sh tree
    fi
done
cargo miri test --locked --example interpreter --features derive,profile
cargo miri test --locked --example interpreter --features concurrent
