#!/bin/sh
# Build each backend separately. --all-features alone would only exercise
# the shared heap, as Cargo features are additive.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all --check
for mode in '' concurrent; do
    cargo test --locked --no-default-features --features "$mode"
    cargo test --locked --features "$mode"
    cargo run --locked --example interpreter --features "$mode"
done
for mode in 'profile serde' 'concurrent serde' 'tokio serde'; do
    cargo test --locked --examples --features "$mode"
    RUSTDOCFLAGS="-Dwarnings" cargo doc --locked --no-deps --features "$mode"
    cargo clippy --locked --all-targets --features "$mode" -- -D warnings
    cargo test --locked --features "$mode"
    cargo test --locked --release --features "$mode"
done
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo run --locked --example tokio_graph --features tokio
cargo run --locked --example tokio_slots --features tokio
python3 validation/consumer.py

shared/tools/check.sh
