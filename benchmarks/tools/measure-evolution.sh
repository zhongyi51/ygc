#!/bin/sh
# The caller builds the binaries first. Run measurements sequentially to
# keep the independent suites from competing with each other for CPU.
set -eu
cd "$(dirname "$0")/.."
cpu=${1:-$(python3 -c 'import os; print(min(os.sched_getaffinity(0)))')}
pair=${2:-$(python3 -c 'import os; print(",".join(map(str, sorted(os.sched_getaffinity(0))[:2])))')}
out=${3:-tmp/measured-evolution}
mkdir -p "$out"
python3 tools/evolution.py run --cpu "$cpu" --seed 123028 --reps 15 --probes 9 --out "$out/main"
python3 tools/evolution.py run --cpu "$cpu" --seed 771965 --reps 15 --probes 9 --out "$out/replication"
python3 tools/evolution.py analyze --combine "$out/main" "$out/replication" --out "$out" --compare before after

python3 tools/evolution.py run --cpu "$cpu" --seed 932004 --reps 11 --probes 7 \
  --engines after eager two us25 us75 sync --cases vm graph-cold graph graph-hot graph-shift cache ast \
  --out "$out/policy" --compare eager after --compare after us25 --compare after us75
python3 tools/evolution.py run --cpu "$pair" --seed 879973 --reps 15 --probes 9 \
  --engines after compiled concurrent --cases ast graph-cold graph graph-hot graph-shift \
  --out "$out/worker" --compare compiled concurrent --compare after concurrent
python3 tools/evolution.py run --cpu "$cpu" --seed 312022 --reps 11 --probes 7 \
  --engines compiled concurrent --cases ast graph-hot --out "$out/one-cpu" --compare compiled concurrent

for suite in auto probes; do
    reps=15
    if [ "$suite" = probes ]; then reps=9; fi
    python3 tools/run.py --cpu "$cpu" --suite "$suite" --seed 242043 --reps "$reps" \
      --engines old new go g1 zgc v8 --cases vm graph-cold graph graph-hot \
      --out "$out/cross/$suite.jsonl.gz"
done
python3 tools/run.py --cpu "$cpu" --suite borrowed --seed 242044 --reps 11 --out "$out/cross/borrowed.jsonl.gz"
python3 tools/analyze.py --folder "$out/cross" --suites auto probes borrowed --subset
