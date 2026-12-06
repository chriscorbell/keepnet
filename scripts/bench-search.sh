#!/usr/bin/env bash
# Benchmarks hub search on a synthetic index (not part of `cargo test`).
#
#   scripts/bench-search.sh <entries> [db-path] [--rounds N] [--shape realistic|compact]
#
# Generates `<entries>` rows of realistic paths into an index.db (default
# target/bench/index-<entries>.db, reused when it already exists), then times
# a fixed suite of queries with a warm cache and prints p50/p95/max per query
# type, plus the file's bytes per entry and a per-table size breakdown. The
# default `--shape realistic` uses deep paths of real-world length (about 110
# characters); `--shape compact` is the older shallow layout. A relative
# `db-path` is relative to where you run the script. The databases are large
# (about 0.85 GB per million entries): delete them when done.
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "usage: $0 <entries> [db-path] [--rounds N]" >&2
  exit 2
fi

# Paths in the arguments mean the caller's directory, but cargo runs from the
# repository root: make the database path absolute first. The second plain
# argument is the path; flags with a value (--rounds N, --query Q,
# --time-sql SQL) are skipped over.
caller=$PWD
args=()
plain=0
skip=0
for a in "$@"; do
  if [ "$skip" = 1 ]; then
    skip=0
  elif [[ $a == --* ]]; then
    skip=1
  else
    plain=$((plain + 1))
    if [ "$plain" = 2 ] && [[ $a != /* ]]; then
      a="$caller/$a"
    fi
  fi
  args+=("$a")
done

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
mkdir -p target/bench/tmp
# Sorting indexes spills to temporary files; keep them with the data.
export SQLITE_TMPDIR="$root/target/bench/tmp"
exec cargo run -q --release -p keepnet-hub --example search_bench -- "${args[@]}"
