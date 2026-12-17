#!/bin/sh
# Stable matrix, runnable from any directory.
set -eu
cd "$(dirname "$0")/.."
features='derive serde profile unstable-config'
cargo fmt --all --check
rustfmt --edition 2021 --check benchmarks/tools/profile_entry.rs benchmarks/tools/thread_clock.rs
cargo fmt --manifest-path benchmarks/Cargo.toml --check
cargo fmt --manifest-path validation/renamed/Cargo.toml --check
cargo check --locked --lib --no-default-features
cargo check --locked --lib --no-default-features --features concurrent
cargo clippy --locked --workspace --all-targets --features "$features" -- -D warnings
cargo clippy --locked --workspace --all-targets --features "$features concurrent" -- -D warnings
cargo test --locked --workspace
cargo test --locked --workspace --features "$features"
cargo test --locked --workspace --release --features "$features"
cargo test --locked --workspace --features "$features concurrent"
cargo test --locked --workspace --release --features "$features concurrent"
cargo test --locked --examples --features "derive profile"
cargo run --locked --example interpreter --features derive
cargo run --locked --manifest-path validation/renamed/Cargo.toml
RUSTDOCFLAGS="-Dwarnings" cargo doc --locked --workspace --no-deps --features "$features concurrent"
