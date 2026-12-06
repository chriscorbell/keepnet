#!/usr/bin/env bash
# Runs a local Keepnet for manual testing: one hub and two agents (node-a and
# node-b) on loopback, plus the Vite dev server with hot reload.
#
#   scripts/dev.sh            hub :47340, Vite :47173 (open http://127.0.0.1:47173)
#   scripts/dev.sh --no-vite  hub serves the built UI (web/dist) on :47340
#   scripts/dev.sh --e2e      fresh state under .dev/e2e, hub on :47440 serving
#                             web/dist, no Vite (used by the Playwright tests);
#                             node-to-node copies are paced to about 1 MiB/s
#                             (KEEPNET_E2E_TRANSFER_BPS=<bytes> changes that)
#   scripts/dev.sh --port <n> put the hub on another port (Playwright passes
#                             KEEPNET_E2E_PORT this way)
#   scripts/dev.sh --reset    wipe .dev/run (hub database, agent configs) first
#   scripts/dev.sh --hub-image <tag>
#                             run the hub from a container image (for example
#                             keepnet-hub:dev, see deploy/README.md) with host
#                             networking instead of the cargo-built binary; the
#                             agents and fixtures still run on the host. The
#                             hub serves the image's own built UI.
#
# Preview tools: the hub finds ffmpeg, vips, magick and soffice on PATH. For PDF
# thumbnails run scripts/fetch-pdfium.sh once; this script then points the hub at
# .dev/tools/pdfium. Startup prints which tools the hub found.
#
# Sign in as "dev" with password "keepnet-dev-password". Fixture files are in
# .dev/files (node-a: a small tree and test videos; node-b: a 100,000-file
# folder). Each agent opens at its fixture folder (`start_path`) and has one
# place: node-a "Media" (media), node-b "Big folder" (big-folder), node-c
# "Archive" (archive). Agents expose the whole filesystem their user can read for
# browsing, like the real thing, but index only their fixture folder
# ([index] roots in the agent config), so a dev run never walks your disk.
# In --e2e mode a third agent, node-c, indexes .dev/files/node-c and writes
# its pid to .dev/e2e/node-c.pid so a test can stop it (offline browsing).
# Ctrl+C stops everything.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

mode=dev
reset=0
port_arg=
hub_image=
while [ $# -gt 0 ]; do
  case "$1" in
    --no-vite) mode=no-vite ;;
    --e2e) mode=e2e ;;
    --reset) reset=1 ;;
    --port) port_arg=${2:?--port needs a number}; shift ;;
    --hub-image) hub_image=${2:?--hub-image needs an image tag}; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done
if [ -n "$hub_image" ] && ! command -v docker >/dev/null 2>&1; then
  echo "dev: --hub-image needs docker" >&2; exit 1
fi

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
[ -z "$port_arg" ] || port=$port_arg
web_port=47173
hub_url="http://127.0.0.1:$port"
files="$root/.dev/files"
mkdir -p "$state"

hub_container=keepnet-dev-hub-$port
pids=()
extra_pids=()
cleanup() {
  trap - EXIT INT TERM
  for pid in "${pids[@]}" "${extra_pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  [ -z "$hub_image" ] || docker rm -f "$hub_container" >/dev/null 2>&1 || true
  wait 2>/dev/null || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [ -n "$hub_image" ]; then
  echo "dev: building agent (the hub runs from image $hub_image)" >&2
  cargo build -q -p keepnet-agent
else
  echo "dev: building hub and agent" >&2
  cargo build -q -p keepnet-hub -p keepnet-agent
fi
hub_bin="$root/target/debug/keepnet-hub"
agent_bin="$root/target/debug/keepnet-agent"

# PDF thumbnails: use the pdfium that scripts/fetch-pdfium.sh installed.
if [ -z "${KEEPNET_PDFIUM_LIB:-}" ]; then
  for lib in "$root"/.dev/tools/pdfium/lib/libpdfium.*; do   # .so on Linux, .dylib on macOS
    if [ -f "$lib" ]; then export KEEPNET_PDFIUM_LIB="$lib"; break; fi
  done
fi

scripts/fixtures.sh "$files"

cat > "$state/hub.toml" <<TOML
listen = "127.0.0.1:$port"
public_url = "$hub_url"
data_dir = "$state/hub-data"
ui_dir = "$root/web/dist"
dev_mode = true
TOML

# In e2e mode, pace node-to-node copies (about 1 MiB/s) so the tests can look at
# one that is half done; KEEPNET_E2E_TRANSFER_BPS changes the pace (0: unlimited,
# and the tests that need a slow copy skip themselves).
transfer_bps=
[ "$mode" != e2e ] || transfer_bps=${KEEPNET_E2E_TRANSFER_BPS:-1048576}
if [ -n "$transfer_bps" ] && [ -z "$hub_image" ]; then
  printf '\n[transfers]\nmax_bytes_per_sec = %s\n' "$transfer_bps" >> "$state/hub.toml"
fi

if [ -n "$hub_image" ]; then
  # The hub in a container: host networking so the host's agents reach it on
  # loopback, the host user so files in hub-data stay yours, and /dev/dri when
  # there is a render node so hardware video encoding can be tried.
  mkdir -p "$state/hub-data"
  hub_docker=(docker run --rm --user "$(id -u):$(id -g)" -v "$state/hub-data:/data"
    -e KEEPNET_LISTEN="127.0.0.1:$port" -e KEEPNET_PUBLIC_URL="$hub_url" -e KEEPNET_DEV_MODE=true)
  [ -z "$transfer_bps" ] || hub_docker+=(-e KEEPNET_TRANSFERS_MAX_BYTES_PER_SEC="$transfer_bps")
  shopt -s nullglob
  render_nodes=(/dev/dri/renderD*)
  shopt -u nullglob
  if [ ${#render_nodes[@]} -gt 0 ]; then
    hub_docker+=(--device /dev/dri)
    for node in "${render_nodes[@]}"; do hub_docker+=(--group-add "$(stat -c %g "$node")"); done
  fi
  printf '%s\n' "$password" | "${hub_docker[@]}" -i "$hub_image" user set-password \
    --username "$user" --password-stdin >/dev/null
  "${hub_docker[@]}" --name "$hub_container" --network host "$hub_image" serve > "$state/hub.log" 2>&1 &
  pids+=($!)
else
  # Create the dev owner account (idempotent: resets the password).
  printf '%s\n' "$password" | "$hub_bin" user set-password --config "$state/hub.toml" \
    --username "$user" --password-stdin >/dev/null

  "$hub_bin" serve --config "$state/hub.toml" > "$state/hub.log" 2>&1 &
  pids+=($!)
fi

for _ in $(seq 1 100); do
  curl -fsS "$hub_url/api/v1/session" >/dev/null 2>&1 && break
  sleep 0.1
done
curl -fsS "$hub_url/api/v1/session" >/dev/null || { cat "$state/hub.log" >&2; exit 1; }

jar="$state/cookies.txt"
curl -fsS -c "$jar" -H 'content-type: application/json' -H 'x-keepnet-csrf: 1' \
  -d "{\"username\":\"$user\",\"password\":\"$password\"}" "$hub_url/api/v1/login" >/dev/null

nodes=(node-a node-b)
[ "$mode" = e2e ] && nodes+=(node-c)
for node in "${nodes[@]}"; do
  cfg="$state/$node.toml"
  if [ ! -f "$cfg" ]; then
    token=$(curl -fsS -b "$jar" -H 'content-type: application/json' -H 'x-keepnet-csrf: 1' \
      -d "{\"node_name\":\"$node\"}" "$hub_url/api/v1/admin/join-tokens" |
      python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')
    "$agent_bin" join "$hub_url" --token "$token" --config "$cfg" --allow-insecure-http >/dev/null
  fi
  # Index only this node's fixture folder, and keep its trash in .dev/run
  # (never at the volume root or in your home folder).
  mkdir -p "$state/trash/$node"
  grep -q '^trash_roots' "$cfg" || {
    printf 'trash_roots = ["%s"]\ntrash_roots_only = true\n' "$state/trash/$node" | cat - "$cfg" > "$cfg.new" && mv "$cfg.new" "$cfg"
    chmod 600 "$cfg"
  }
  grep -q '^\[index\]' "$cfg" || printf '\n[index]\nroots = ["%s"]\n' "$files/$node" >> "$cfg"
  # Open the node at its fixture folder and give it one place, so the UI
  # (and the e2e tests) have a predictable start folder and sidebar shortcut.
  # start_path is a top-level key, so it goes before any table; [[places]]
  # is a table of its own and goes at the end.
  case "$node" in
    node-a) place_name=Media place_dir=media ;;
    node-b) place_name="Big folder" place_dir=big-folder ;;
    *) place_name=Archive place_dir=archive ;;
  esac
  grep -q '^start_path' "$cfg" || {
    printf 'start_path = "%s"\n' "$files/$node" | cat - "$cfg" > "$cfg.new" && mv "$cfg.new" "$cfg"
    chmod 600 "$cfg"
  }
  grep -q '^\[\[places\]\]' "$cfg" ||
    printf '\n[[places]]\nname = "%s"\npath = "%s"\n' "$place_name" "$files/$node/$place_dir" >> "$cfg"
  "$agent_bin" run --config "$cfg" > "$state/$node.log" 2>&1 &
  if [ "$node" = node-c ]; then
    # Tests stop node-c on purpose; it isn't one of the processes whose exit
    # ends the run (cleanup still stops it).
    echo $! > "$state/node-c.pid"
    extra_pids+=($!)
  else
    pids+=($!)
  fi
done

echo "dev: hub $hub_url (logs in $state), user '$user' / '$password'" >&2
# Which preview tools did the hub find? (Detection runs in the background at
# startup; the capabilities endpoint waits for it.)
if tools=$(curl -fsS --max-time 30 -b "$jar" "$hub_url/api/v1/previews/capabilities" 2>/dev/null); then
  printf '%s' "$tools" | python3 -c '
import json, sys
c = json.load(sys.stdin)
found = [t["name"] for t in c["tools"] if t["available"]]
missing = [t["name"] for t in c["tools"] if not t["available"]]
hw = c.get("hw_accel", "none")
print("dev: preview tools found: " + (", ".join(found) or "none") + "; missing: " + (", ".join(missing) or "none") + "; video encoding: " + hw)
' >&2 || echo "dev: could not read the preview capabilities" >&2
else
  echo "dev: preview capabilities not available from this hub" >&2
fi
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
