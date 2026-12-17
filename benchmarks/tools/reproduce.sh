#!/bin/sh
# Run from any directory. Relative output paths are under benchmarks/.
set -eu
cd "$(dirname "$0")/.."
cpu=${1:-$(python3 -c 'import os; print(min(os.sched_getaffinity(0)))')}
out=${2:-tmp/reproduction}
mkdir -p "$out"
{
    printf 'Source commit '
    git rev-parse HEAD 2>/dev/null || echo 'source archive'
    printf 'Baseline '
    grep -A3 '^name = "gc"$' Cargo.lock | tail -3
    printf 'Host kernel + architecture '
    uname -rm
    LC_ALL=C lscpu | grep -E 'Model name|Thread\(s\)|Socket\(s\)|Core\(s\)' || true
    if test -f /sys/fs/cgroup/cpu.max; then
        printf 'CPU quota and period (cgroup v2) '
        cat /sys/fs/cgroup/cpu.max
    fi
    printf 'Allowed logical CPUs '
    sed -n 's/Cpus_allowed_list:[[:space:]]*//p' /proc/self/status
    echo "Timed processes pinned to CPU $cpu. Three warm-up rounds for auto, probes, controlled, threshold and borrowed."
    rustc --version --verbose
    cargo -V
    python3 -V
    cc --version | sed -n '1p'
    ldd --version | sed -n '1p'
    valgrind --version
    go version
    java -version 2>&1
    javac -version
    node --version
    node -p "'V8 ' + process.versions.v8"
    echo
    echo "tools/reproduce.sh $cpu $out"
} > "$out/environment.txt"
python3 tools/build.py --probes
measure() {
    python3 tools/run.py --cpu "$cpu" --suite "$1" --reps "$2" --out "$out/$1.jsonl.gz"
}
measure auto 15
measure probes 9
measure controlled 9
measure threshold 9
measure borrowed 11
python3 tools/degree.py --cpu "$cpu" --reps 11 --folder "$out"
python3 tools/analyze.py --folder "$out"
python3 tools/callgrind.py --out "$out/callgrind"
# Repeat default workloads in a different randomized order, keeping each run.
python3 tools/run.py --suite auto --cpu "$cpu" --reps 15 --seed 731927 --out "$out/replication/auto.jsonl.gz"
python3 tools/analyze.py --folder "$out/replication" --suites auto
python3 tools/report.py --folder "$out" --out "$out/report.html"
node tools/check-report.js "$out/report.html"
