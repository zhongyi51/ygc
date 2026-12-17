#!/usr/bin/env bash
# Usage: tools/run-study.sh OUT MULTI_CPUSET ONE_CPU [suite ...]
set -euo pipefail
cd "$(dirname "$0")/.."
out=$1
many=$2
one=$3
shift 3
if (( $# == 0 ));then set -- tokio share service isolation sync one scale pressure;fi
seed=${SEED:-20261218}
mkdir -p "$out"
{
    echo "Runtime and harness revision"
    git rev-parse HEAD 2>/dev/null || echo "source archive"
    echo "CPU sets $many / $one"
    echo "Order seed $seed, suites $*, reps ${REPS:-15 or 11}"
    date -u +"%Y-%m-%d %H:%M:%S UTC"
    uname -rm
    LC_ALL=C lscpu | grep -E 'Model name|Thread\(s\)|Socket\(s\)|Core\(s\)' || true
    if test -r /sys/fs/cgroup/cpu.max; then cat /sys/fs/cgroup/cpu.max; fi
    if test -r /sys/fs/cgroup/memory.max; then cat /sys/fs/cgroup/memory.max; fi
    rustc -Vv
    cargo -V
    python3 -V
    cc --version | sed -n '1p'
    ldd --version | sed -n '1p'
    go version || true
    java -version 2>&1 || true
    javac -version || true
    node -v || true
    node -p "'V8 ' + process.versions.v8" || true
    valgrind --version || true
    sha256sum lab/target/bin/* lab/Cargo.lock Cargo.lock
} >"$out/environment.txt"
for suite; do
    cpus=$many
    reps=15
    case "$suite" in
        one) cpus=$one; reps=11;;
        scale|pressure|isolation|service) reps=11;;
    esac
    python3 tools/measure.py "$suite" --seed "$seed" --cpus "$cpus" --out "$out/$suite.jsonl.gz" --reps "${REPS:-$reps}"
done
