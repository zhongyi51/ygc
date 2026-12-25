#!/usr/bin/env bash
# Run with a nightly toolchain including rust-src and Miri.
set -euo pipefail
cd "$(dirname "$0")/.."
kind="${1:-miri}"
case "$kind" in
    miri|tree)
        flags="-Zmiri-symbolic-alignment-check"
        if [[ "$kind" == tree ]]; then flags="$flags -Zmiri-tree-borrows"; fi
        export MIRIFLAGS="$flags ${MIRIFLAGS:-}"
        # parking_lot_core 0.9.12 word_lock.rs casts a queue word back
        # to a pointer on park. Keep strict provenance for the GC itself,
        # and Miri's default provenance for tests that park OS threads.
        MIRIFLAGS="-Zmiri-strict-provenance $MIRIFLAGS" cargo miri test --locked --lib --test closed --test cohort --test guard --test lifetime --test once --test oracle --test pages --test publication --test race -- --skip mailbox::tests
        if [[ "$kind" == miri ]]; then
            cargo miri test --locked --lib mailbox::tests
        fi
        ;;
    thread|address)
        export RUSTFLAGS="-Zsanitizer=$kind -Cforce-frame-pointers=yes"
        export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/$kind}"
        if [[ "$kind" == thread ]]; then
            export TSAN_OPTIONS=halt_on_error=1
            cargo test --locked -Zbuild-std --target x86_64-unknown-linux-gnu --workspace --all-features --tests
        else
            export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1
            cargo test --locked --release --target x86_64-unknown-linux-gnu --workspace --all-features --tests
        fi
        ;;
    *) echo "Usage: $0 [miri|tree|thread|address]" >&2; exit 2;;
esac
