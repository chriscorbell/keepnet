#!/usr/bin/env bash
# Measures the agent's index walk on a generated tree (100,000 files): peak and
# settled memory, walk throughput and idle CPU. Runs the ignored footprint
# tests of the agent crate in release mode against a loopback fake hub.
# KEEPNET_IDLE_SECS=60 lengthens the idle sampling window after the walk
# (default 10 s); scripts/bench-agent.sh runs this with 60 s plus the throttle
# comparison. Linux only. Never touches the real filesystem: the tree lives in a temp dir.
set -euo pipefail
cd "$(dirname "$0")/.."
exec cargo test --release -p keepnet-agent --test footprint -- --ignored --nocapture --test-threads=1 "$@"
