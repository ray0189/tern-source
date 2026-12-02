#!/bin/bash
# Run every WPT group in tests/wpt/groups.txt in parallel (one Tern per group).
# Usage: tests/wpt/run-all.sh LABEL [BINARY]   (extra env such as TERN_PREFS is inherited)
set -u
cd "$(dirname "$0")/../.."
LABEL=$1; BIN=${2:-target/release/tern}; i=0
while read -r G; do
  i=$((i+1))
  python3 tests/wpt/run.py --binary "$BIN" --batch 50 --timeout 15 --out "tests/wpt/results/$LABEL-$i.json" $G > "tests/wpt/results/$LABEL-$i.log" 2>&1 &
done < tests/wpt/groups.txt
wait
python3 tests/wpt/summarize.py tests/wpt/results/$LABEL-*.json > tests/wpt/results/$LABEL-summary.txt
python3 tests/wpt/summarize.py tests/wpt/results/$LABEL-*.json --markdown > tests/wpt/results/$LABEL-summary.md
tail -n 50 tests/wpt/results/$LABEL-summary.txt
