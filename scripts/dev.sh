#!/usr/bin/env bash
# Runs a local Keepnet for manual testing: one hub and two agents (node-a and
# node-b) on loopback, plus the Vite dev server with hot reload.
#
#   scripts/dev.sh            hub :47340, Vite :47173 (open http://127.0.0.1:47173)
#   scripts/dev.sh --no-vite  hub serves the built UI (web/dist) on :47340
#   scripts/dev.sh --e2e      fresh state under .dev/e2e, hub on :47440 serving
#                             web/dist, no Vite (used by the Playwright tests)
#   scripts/dev.sh --reset    wipe .dev/run (hub database, agent configs) first
#
# Sign in as "dev" with password "keepnet-dev-password". Fixture files are in
# .dev/files (node-a: a small tree and test videos; node-b: a 100,000-file
# folder). Agents expose the whole filesystem their user can read, like the
# real thing; the fixtures just give you known paths. Ctrl+C stops everything.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

mode=dev
reset=0
for arg in "$@"; do
  case "$arg" in
    --no-vite) mode=no-vite ;;
    --e2e) mode=e2e ;;
    --reset) reset=1 ;;
    -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

user=dev
password=keepnet-dev-password
if [ "$mode" = e2e ]; then
  port=47440
  state="$root/.dev/e2e"
  rm -rf "$state"
else
  port=47340
  state="$root/.dev/run"
  [ "$reset" = 1 ] && rm -rf "$state"
fi
web_port=47173
hub_url="http://127.0.0.1:$port"
files="$root/.dev/files"
mkdir -p "$state"

pids=()
cleanup() {
  trap - EXIT INT TERM
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

echo "dev: building hub and agent" >&2
cargo build -q -p keepnet-hub -p keepnet-agent
hub_bin="$root/target/debug/keepnet-hub"
agent_bin="$root/target/debug/keepnet-agent"

scripts/fixtures.sh "$files"

cat > "$state/hub.toml" <<TOML
listen = "127.0.0.1:$port"
public_url = "$hub_url"
data_dir = "$state/hub-data"
ui_dir = "$root/web/dist"
dev_mode = true
TOML

# Create the dev owner account (idempotent: resets the password).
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
  if [ ! -f "$cfg" ]; then
    token=$(curl -fsS -b "$jar" -H 'content-type: application/json' -H 'x-keepnet-csrf: 1' \
      -d "{\"node_name\":\"$node\"}" "$hub_url/api/v1/admin/join-tokens" |
      python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')
    "$agent_bin" join "$hub_url" --token "$token" --config "$cfg" --allow-insecure-http >/dev/null
  fi
  "$agent_bin" run --config "$cfg" > "$state/$node.log" 2>&1 &
  pids+=($!)
done

echo "dev: hub $hub_url (logs in $state), user '$user' / '$password'" >&2
echo "dev: fixtures: node-a:$files/node-a  node-b:$files/node-b/big-folder" >&2

if [ "$mode" = dev ]; then
  [ -d web/node_modules ] || pnpm -C web install
  echo "dev: UI with hot reload at http://127.0.0.1:$web_port" >&2
  KEEPNET_HUB_URL="$hub_url" KEEPNET_WEB_PORT="$web_port" pnpm -C web dev --host 127.0.0.1 &
  pids+=($!)
else
  [ -f web/dist/index.html ] || echo "dev: web/dist is missing; run 'pnpm -C web build'" >&2
  echo "dev: UI at $hub_url" >&2
fi

wait -n "${pids[@]}"
echo "dev: a process exited; stopping" >&2
