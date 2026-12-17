#!/bin/sh
# Linux x86-64 supplement, using both vector and after binaries.
set -eu
cd "$(dirname "$0")/.."
cpu=${1:-$(python3 -c 'import os; print(min(os.sched_getaffinity(0)))')}
out=${2:-tmp/measured-evolution}
python3 tools/evolution.py run --thread-clock --cpu "$cpu" --seed 310956 --probes 21 \
  --cases graph-hot graph-shift graph-cold graph ast vm --out "$out/thread"
python3 tools/evolution.py run --cpu "$cpu" --seed 955320 --engines vector after \
  --cases graph-hot graph-shift --reps 21 --probes 0 --out "$out/pool/app"
python3 tools/evolution.py run --thread-clock --cpu "$cpu" --seed 955196 --engines vector after \
  --cases graph-hot graph-shift --probes 21 --out "$out/pool/clock"
python3 tools/evolution.py analyze --combine "$out/pool/app" "$out/pool/clock" \
  --out "$out/pool" --compare vector after --align-pools
