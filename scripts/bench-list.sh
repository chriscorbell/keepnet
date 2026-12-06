#!/usr/bin/env bash
# Times listing a 10,000-entry folder through the hub API with a real agent on
# loopback (release build): median and p95 over many runs. Target: under
# 300 ms. Everything lives in a temp dir; nothing touches your disk.
#
#   scripts/bench-list.sh               30 timed runs
#   KEEPNET_BENCH_RUNS=100 scripts/bench-list.sh
set -euo pipefail
cd "$(dirname "$0")/.."
exec cargo test --release -p keepnet-hub --test perf_list -- --ignored --nocapture --test-threads=1 "$@"
