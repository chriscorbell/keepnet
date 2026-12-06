#!/usr/bin/env bash
# Measures the agent's footprint and manners (Linux, release build):
#
#   1. idle: RSS right after start, then after a 100,000-file walk with
#      watchers on, sampled from /proc every second for KEEPNET_IDLE_SECS
#      (default 60) with the CPU share per 10 s. Targets: under 30 MB RSS,
#      near 0% CPU.
#   2. walk: throughput and peak RSS of the 100,000-file walk.
#   3. throttle: a competing CPU task's throughput while the walker runs with
#      and without its low priority and pauses (perf_throttle.rs).
#
#   scripts/bench-agent.sh              everything
#   scripts/bench-agent.sh idle         parts 1 and 2 only
#   scripts/bench-agent.sh throttle     part 3 only
#
# The trees live in temp dirs; nothing touches the rest of your disk.
set -euo pipefail
cd "$(dirname "$0")/.."

part=${1:-all}
export KEEPNET_IDLE_SECS=${KEEPNET_IDLE_SECS:-60}
case "$part" in
  all|idle|throttle) ;;
  *) echo "usage: $0 [all|idle|throttle]" >&2; exit 2 ;;
esac

if [ "$part" != throttle ]; then
  cargo test --release -p keepnet-agent --test footprint -- --ignored --nocapture --test-threads=1
fi
if [ "$part" != idle ]; then
  cargo test --release -p keepnet-agent --test perf_throttle -- --ignored --nocapture --test-threads=1
fi
