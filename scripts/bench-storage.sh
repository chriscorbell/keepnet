#!/usr/bin/env bash
# Benchmarks the Storage page's query (the largest files across the index)
# on a synthetic index, and the cost of its index at ingest (not part of
# `cargo test`).
#
#   scripts/bench-storage.sh <entries> [db-path] [--rounds N] [--hidden-boost N] [--ingest-rows N]
#
# Generates `<entries>` rows (default database target/bench/storage-<entries>.db,
# reused when it exists; an index database made by scripts/bench-search.sh
# works too), times first, deep and per-node pages with and without
# exclude_hidden, prints the query plans, and compares ingest speed with and
# without the index. The database is large (about 0.5 GB per million
# entries): delete it when done.
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "usage: $0 <entries> [db-path] [--rounds N] [--hidden-boost N] [--ingest-rows N]" >&2
  exit 2
fi

# A relative database path means the caller's directory, but cargo runs from
# the repository root: make the second plain argument absolute. Flags with a
# value are skipped over.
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
# Building indexes spills to temporary files; keep them with the data.
export SQLITE_TMPDIR="$root/target/bench/tmp"
exec cargo run -q --release -p keepnet-hub --example storage_bench -- "${args[@]}"
