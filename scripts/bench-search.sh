#!/usr/bin/env bash
# Benchmarks hub search on a synthetic index (not part of `cargo test`).
#
#   scripts/bench-search.sh <entries> [db-path] [--rounds N]
#
# Generates `<entries>` rows of realistic paths into an index.db (default
# target/bench/index-<entries>.db, reused when it already exists), then times
# a fixed suite of queries with a warm cache and prints p50/p95/max per query
# type. The databases are large (about 0.5 GB per million entries): delete
# them when done.
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "usage: $0 <entries> [db-path] [--rounds N]" >&2
  exit 2
fi

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
mkdir -p target/bench/tmp
# Sorting indexes spills to temporary files; keep them with the data.
export SQLITE_TMPDIR="$root/target/bench/tmp"
exec cargo run -q --release -p keepnet-hub --example search_bench -- "$@"
