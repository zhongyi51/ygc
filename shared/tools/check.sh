#!/usr/bin/env bash
# Stable toolchain, plus toolchain-independent validation of the study logic.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
rustfmt --edition 2021 --check tests/ui/drop_policy.rs
cargo fmt --manifest-path lab/Cargo.toml --check
cargo clippy --locked --workspace --all-features --all-targets -- -Dwarnings
cargo clippy --locked --no-default-features --all-targets -- -Dwarnings
for mode in local upstream shared shared,sampler shared,arrivals local,facade shared,facade; do
    cargo clippy --locked --manifest-path lab/Cargo.toml --no-default-features --features "$mode" --all-targets -- -Dwarnings
done
for mode in facade facade,api/concurrent; do
    cargo clippy --locked --manifest-path lab/Cargo.toml --no-default-features --features "$mode" --example direct -- -Dwarnings
done
cargo test --locked --no-default-features
cargo test --locked --no-default-features --features tokio
cargo test --locked --workspace
cargo test --locked --workspace --all-features
cargo test --locked --workspace --release --all-features
cargo test --locked --manifest-path lab/Cargo.toml --example large
RUSTDOCFLAGS="-Dwarnings" cargo doc --locked --workspace --all-features --no-deps
cargo run --locked --features tokio --example async_graph
cargo run --locked --features tokio --example bounded_service
cargo run --locked --example borrowed_vm
python3 tools/check_derive.py
python3 tools/check_consumer.py
python3 tools/test_tools.py
