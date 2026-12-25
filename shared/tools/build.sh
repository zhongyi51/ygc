#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../lab"
mkdir -p target/bin
cc -O2 ../../benchmarks/tools/rss.c -o target/bin/rss
if (( $# == 0 )); then set -- shared local upstream; fi
for variant; do
    cargo build --release --locked --no-default-features --features "$variant"
    cp "${CARGO_TARGET_DIR:-target}/release/ygc-lab" "target/bin/$variant"
done
