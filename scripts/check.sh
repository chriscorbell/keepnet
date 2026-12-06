#!/usr/bin/env bash
# Runs every check: privacy scan, Rust format/lint/tests, agent cross builds,
# proto TypeScript freshness, web install/typecheck/lint/tests/build/size
# budget, and the end-to-end proofs (Range relay, video seek, 100k-row
# virtualized list, folder upload probe).
#
#   scripts/check.sh           everything
#   scripts/check.sh --fast    skip cross builds and Playwright end-to-end tests
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

fast=0
[ "${1:-}" = "--fast" ] && fast=1

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
failures=()
run() {
  local name=$1; shift
  step "$name"
  if "$@"; then :; else failures+=("$name"); fi
}

privacy_scan() {
  # The repo is public: nothing about anyone's private infrastructure may be
  # committed. The patterns to scan for are private too, so they live in a
  # git-ignored file: .privacy-patterns.local (one extended regex), or the
  # `git grep ... -E '<pattern>'` line of a git-ignored AGENTS.local.md.
  local pattern=""
  if [ -f .privacy-patterns.local ]; then
    pattern=$(head -n 1 .privacy-patterns.local)
  elif [ -f AGENTS.local.md ]; then
    pattern=$(grep -m1 -o "git grep -n -i -E '[^']*'" AGENTS.local.md | sed -E "s/^git grep -n -i -E '//; s/'$//") || true
  fi
  if [ -z "$pattern" ]; then
    echo "privacy scan: no local pattern file; skipped"
    return 0
  fi
  local hits
  # Lockfiles are excluded: package names there match generic words.
  hits=$(git grep -n -i -E "$pattern" -- . ':!AGENTS.local.md' ':!Cargo.lock' ':!web/pnpm-lock.yaml' || true)
  if [ -n "$hits" ]; then
    echo "$hits"
    echo "privacy scan: review the matches above" >&2
    return 1
  fi
  echo "privacy scan: clean"
}

cross_build() {
  if command -v cargo-zigbuild >/dev/null && command -v zig >/dev/null; then
    # Windows: full build. macOS: the library (all agent code except the thin
    # main.rs); linking a macOS binary needs the Apple SDK frameworks.
    cargo zigbuild -q -p keepnet-agent --target x86_64-pc-windows-gnu &&
      cargo zigbuild -q -p keepnet-agent --lib --target aarch64-apple-darwin
  else
    echo "cargo-zigbuild or zig not found: falling back to cargo check (ring needs a C" >&2
    echo "cross compiler for these targets, so this can fail on machines without one)" >&2
    cargo check -q -p keepnet-agent --target x86_64-pc-windows-gnu &&
      cargo check -q -p keepnet-agent --target aarch64-apple-darwin
  fi
}

e2e() {
  cargo build -q -p keepnet-hub -p keepnet-agent &&
    pnpm -C web exec playwright install chromium >/dev/null &&
    pnpm -C web e2e
}

run "privacy scan" privacy_scan
run "cargo fmt" cargo fmt --all --check
run "cargo clippy" cargo clippy -q --workspace --all-targets -- -D warnings
# Includes the proto TypeScript freshness test (crates/keepnet-proto/tests/ts_bindings.rs)
# and the Rust end-to-end Range relay / zip tests with the real agent.
run "cargo test" cargo test -q --workspace
[ "$fast" = 1 ] || run "agent cross builds (windows, macos)" cross_build
run "web install" pnpm -C web install --frozen-lockfile
run "web typecheck" pnpm -C web typecheck
run "web lint" pnpm -C web lint
run "web unit tests" pnpm -C web test
run "web build" pnpm -C web build
run "web size budget" pnpm -C web size
[ "$fast" = 1 ] || run "end-to-end proofs (Playwright)" e2e

echo
if [ ${#failures[@]} -gt 0 ]; then
  printf '\033[31mFAILED:\033[0m %s\n' "${failures[@]}"
  exit 1
fi
printf '\033[32mAll checks passed.\033[0m\n'
