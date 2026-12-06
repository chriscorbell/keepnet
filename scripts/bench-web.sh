#!/usr/bin/env bash
# Browser performance measurements (Playwright, headless Chromium) against the
# production UI build served by a release-build hub with two real agents on
# loopback:
#
#   - cold load: no HTTP cache, 2 ms latency and 100 Mbit/s, time until the
#     first file rows are in the DOM (small folder and a 10,000-entry folder),
#     JavaScript on the wire, and a check that no viewer chunk loads
#   - time to the first rows of 10,000- and 100,000-entry folders (warm cache,
#     and by opening the folder inside the running app)
#
#   scripts/bench-web.sh [playwright args, e.g. cold-load]
#   KEEPNET_PERF_RUNS=20 scripts/bench-web.sh      more runs per measurement
#   KEEPNET_E2E_PORT=48300 scripts/bench-web.sh    another hub port
#
# Fixtures come from scripts/fixtures.sh (.dev/files, including a 100,000-file
# folder on first use, which takes a minute). State lives in .dev/bench and is
# wiped on every run. Uses the hub's release build: the debug build lists and
# serves several times slower.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

port=${KEEPNET_E2E_PORT:-47450}
hub_url="http://127.0.0.1:$port"
state="$root/.dev/bench"
files="$root/.dev/files"
user=dev
password=keepnet-dev-password

cargo build -q --release -p keepnet-hub -p keepnet-agent
pnpm -C web install --frozen-lockfile >/dev/null
pnpm -C web build >/dev/null
pnpm -C web exec playwright install chromium >/dev/null
scripts/fixtures.sh "$files"

rm -rf "$state"
mkdir -p "$state"
pids=()
cleanup() {
  trap - EXIT INT TERM
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  # The 10,000-entry folder the specs make in node-a's fixtures; the e2e suite
  # shares those fixtures and doesn't expect it.
  rm -rf "$files/node-a/perf-10k"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

hub_bin="$root/target/release/keepnet-hub"
agent_bin="$root/target/release/keepnet-agent"
cat > "$state/hub.toml" <<TOML
listen = "127.0.0.1:$port"
public_url = "$hub_url"
data_dir = "$state/hub-data"
ui_dir = "$root/web/dist"
dev_mode = true
TOML
printf '%s\n' "$password" | "$hub_bin" user set-password --config "$state/hub.toml" \
  --username "$user" --password-stdin >/dev/null
"$hub_bin" serve --config "$state/hub.toml" > "$state/hub.log" 2>&1 &
pids+=($!)
for _ in $(seq 1 100); do
  curl -fsS "$hub_url/api/v1/session" >/dev/null 2>&1 && break
  sleep 0.1
done
curl -fsS "$hub_url/api/v1/session" >/dev/null || { cat "$state/hub.log" >&2; exit 1; }

jar="$state/cookies.txt"
curl -fsS -c "$jar" -H 'content-type: application/json' -H 'x-keepnet-csrf: 1' \
  -d "{\"username\":\"$user\",\"password\":\"$password\"}" "$hub_url/api/v1/login" >/dev/null
for node in node-a node-b; do
  cfg="$state/$node.toml"
  token=$(curl -fsS -b "$jar" -H 'content-type: application/json' -H 'x-keepnet-csrf: 1' \
    -d "{\"node_name\":\"$node\"}" "$hub_url/api/v1/admin/join-tokens" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')
  "$agent_bin" join "$hub_url" --token "$token" --config "$cfg" --allow-insecure-http >/dev/null
  mkdir -p "$state/trash/$node"
  printf 'trash_roots = ["%s"]\ntrash_roots_only = true\n' "$state/trash/$node" | cat - "$cfg" > "$cfg.new"
  mv "$cfg.new" "$cfg"
  chmod 600 "$cfg"
  # Index only the fixture folder, never the rest of the disk.
  printf '\n[index]\nroots = ["%s"]\n' "$files/$node" >> "$cfg"
  "$agent_bin" run --config "$cfg" > "$state/$node.log" 2>&1 &
  pids+=($!)
done

cd web
KEEPNET_PERF_REUSE=1 KEEPNET_E2E_PORT="$port" pnpm bench "$@"
