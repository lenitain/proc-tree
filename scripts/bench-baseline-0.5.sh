#!/usr/bin/env bash
# RUN-04 baseline benchmark runner for the 0.5 implementation.
#
# Usage:  bash scripts/bench-baseline-0.5.sh [runs]
# Runs the timing suite `runs` times (default 3), the allocation suite once,
# and writes raw TSVs to benchmarks/data/runs/. The noise spread across runs is
# computed into benchmarks/data/runs/spread.tsv.
#
# Requirement: CPU governor + load should be left as-is; run on an idle
# machine for the first measurement. These numbers are the baseline that all
# future performance judgments compare against (plan Step 04).
set -u

cd "$(dirname "$0")/.."

RUNS="${1:-3}"
OUT="benchmarks/data/runs"
mkdir -p "$OUT"

echo "== building bench binaries (release, compat_0_5) =="
cargo bench --features compat_0_5 --no-run >/dev/null 2>&1 || { echo "build failed"; exit 1; }

TIMING="$(ls -t target/release/deps/baseline_0_5-* | grep -v '\.d$' | head -1)"
ALLOC="$(ls -t target/release/deps/alloc_0_5-* | grep -v '\.d$' | head -1)"

{
  echo "# $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "# commit: $(git rev-parse HEAD 2>/dev/null || echo unknown)"
  echo "# uname: $(uname -sr)"
  echo "# cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | xargs)"
  echo "# cores: $(nproc)"
  echo "# governor: $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo n/a)"
  echo "# rustc: $(rustc --version)"
} > "$OUT/machine.txt"

for i in $(seq 1 "$RUNS"); do
  echo "== timing run $i/$RUNS =="
  "$TIMING" > "$OUT/run-$i.tsv" 2>&1 || { echo "run $i failed"; exit 1; }
done

echo "== allocation run =="
"$ALLOC" > "$OUT/alloc.tsv" 2>&1 || { echo "alloc run failed"; exit 1; }

echo "== computing spread across $RUNS runs =="
python3 - "$OUT" "$RUNS" <<'PY'
import sys, statistics
out, runs = sys.argv[1], int(sys.argv[2])
rows = {}
for i in range(1, runs + 1):
    with open(f"{out}/run-{i}.tsv") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            parts = line.rstrip("\n").split("\t")
            rows.setdefault(parts[0], []).append(float(parts[1]))
with open(f"{out}/spread.tsv", "w") as f:
    f.write("metric\tmedian_ns_op\tmin_ns_op\tmax_ns_op\tspread_pct\tstable\n")
    for name, vals in sorted(rows.items()):
        med, lo, hi = statistics.median(vals), min(vals), max(vals)
        spread = (hi - lo) / med * 100 if med else 0
        f.write(f"{name}\t{med:.2f}\t{lo:.2f}\t{hi:.2f}\t{spread:.1f}\t{'yes' if spread <= 10 else 'no'}\n")
PY

echo "== done: benchmarks/data/runs/ =="
ls "$OUT"
