#!/bin/sh
# Build each backend separately. --all-features alone would only exercise
# the shared heap, as Cargo features are additive.
set -eu
cd "$(dirname "$0")/.."
features='derive serde profile unstable-config'
cargo fmt --all --check
cargo fmt --manifest-path local/Cargo.toml --all --check
rustfmt --edition 2021 --check src/handles.rs benchmarks/tools/profile_entry.rs benchmarks/tools/thread_clock.rs
cargo fmt --manifest-path benchmarks/Cargo.toml --check
cargo fmt --manifest-path validation/renamed/Cargo.toml --check

for mode in '' concurrent; do
    cargo test --locked --no-default-features --features "$mode"
    cargo test --locked --features "$mode"
    cargo run --locked --example interpreter --features "$mode"
    cargo run --locked --manifest-path validation/renamed/Cargo.toml --features "$mode"
    cargo test --locked --examples --features "$features $mode"
    RUSTDOCFLAGS="-Dwarnings" cargo doc --locked --no-deps --features "$features $mode"
done
for mode in "$features" "$features local-mark" 'concurrent serde' 'tokio serde'; do
    cargo clippy --locked --all-targets --features "$mode" -- -D warnings
    cargo test --locked --features "$mode"
    cargo test --locked --release --features "$mode"
done
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo run --locked --example tokio_graph --features tokio
cargo run --locked --example tokio_slots --features tokio
python3 validation/consumer.py

# Compatibility package for applications still using Finalize.
legacy() {
    op=$1
    shift
    cargo "$op" --locked --manifest-path local/Cargo.toml --workspace "$@"
}
legacy check --lib --no-default-features
legacy check --lib --no-default-features --features concurrent
legacy test
for mode in "$features" "$features concurrent"; do
    legacy clippy --all-targets --features "$mode" -- -D warnings
    legacy test --features "$mode"
    legacy test --release --features "$mode"
done
RUSTDOCFLAGS="-Dwarnings" legacy doc --no-deps --features "$features concurrent"
shared/tools/check.sh
