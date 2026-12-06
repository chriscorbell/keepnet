#!/usr/bin/env bash
# Smoke test for the container images: builds the hub (`standard`) and agent
# images, runs them against each other on a private docker network and checks
# the whole path an operator follows:
#
#   - the hub serves its own HTTPS from a throwaway certificate (made with a
#     throwaway CA)
#   - the owner signs in and creates a join token
#   - the agent container enrolls from KEEPNET_HUB_URL / KEEPNET_JOIN_TOKEN,
#     trusting the certificate through KEEPNET_CA_CERT
#   - the node comes online and a mounted folder lists through the hub's API
#   - both containers report healthy (the images' own health checks)
#   - restarting the agent reconnects with its saved credential and doesn't
#     enroll again, even though the token variable is still set
#
# Only 127.0.0.1 is published, on a port docker picks. Everything it creates
# (containers, network, volumes, temp files) is removed on every exit path;
# the images stay (keepnet-hub:check-<key>, keepnet-agent:check-<key>, tagged
# per checkout, see scripts/lib/checkout.sh) so a rerun is fast. Each checkout
# also gets its own cargo build cache inside the image builds (CARGO_CACHE_ID),
# so checkouts with different sources never share compiled crates.
# Every wait has a time limit (the builds get 20 minutes each, under the 45
# minutes scripts/check.sh gives this whole script).
#
#   scripts/check-containers.sh            build both images and run the test
#   scripts/check-containers.sh --keep     leave the containers and network up on
#                                          failure, for a look (remove them later
#                                          with: docker rm -f <names>)
#
# Needs docker and openssl; without them the script says so and exits 0 (so
# scripts/check.sh still passes on a machine without docker).
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
# shellcheck source=scripts/lib/checkout.sh
. "$root/scripts/lib/checkout.sh"

keep=0
case "${1:-}" in
  "") ;;
  --keep) keep=1 ;;
  -h|--help) sed -n '2,28p' "$0"; exit 0 ;;
  *) echo "check-containers: unknown argument '$1' (try --help)" >&2; exit 2 ;;
esac

if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  echo "check-containers: docker is not available; skipping the container smoke test" >&2
  exit 0
fi
if ! command -v openssl >/dev/null 2>&1 || ! command -v curl >/dev/null 2>&1; then
  echo "check-containers: openssl and curl are needed; skipping the container smoke test" >&2
  exit 0
fi

key=$(checkout_key "$root")
hub_image=keepnet-hub:check-$key
agent_image=keepnet-agent:check-$key
mapfile -t build_args < <(checkout_label "$root")
build_args+=(--build-arg "CARGO_CACHE_ID=$key")
run=$(openssl rand -hex 4)
net=keepnet-check-$run
hub=keepnet-check-hub-$run      # also the hub's name on the private network
agent=keepnet-check-agent-$run
hub_vol=$net-hub-data
agent_vol=$net-agent-config
tmp=        # made after the images build, so an early failure leaves nothing behind
setpw=$hub-setpw
owner=owner
password=check-container-password
node='node-a'
failed=1

log() { printf 'check-containers: %s\n' "$*" >&2; }

cleanup() {
  local status=$?
  if [ "$failed" != 0 ]; then
    for c in "$hub" "$agent"; do
      if docker inspect "$c" >/dev/null 2>&1; then
        echo "---- docker logs $c (last 40 lines)" >&2
        docker logs --tail 40 "$c" >&2 2>&1 || true
      fi
    done
  fi
  if [ "$failed" != 0 ] && [ "$keep" = 1 ]; then
    log "--keep: left $hub, $agent, network $net and ${tmp:-no temp folder} in place"
    exit "$status"
  fi
  docker rm -f -v "$agent" "$hub" "$setpw" >/dev/null 2>&1 || true
  docker network rm "$net" >/dev/null 2>&1 || true
  docker volume rm -f "$hub_vol" "$agent_vol" >/dev/null 2>&1 || true
  [ -z "$tmp" ] || rm -rf "$tmp"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

die() { log "FAILED: $*"; exit 1; }

# wait_until <seconds> <description> <command...>: polls once a second.
wait_until() {
  local limit=$1 what=$2 i=0; shift 2
  while ! "$@" >/dev/null 2>&1; do
    i=$((i + 1))
    [ "$i" -lt "$limit" ] || die "timed out after ${limit}s waiting for $what"
    sleep 1
  done
}

health() { docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' "$1" 2>/dev/null; }
is_healthy() { [ "$(health "$1")" = healthy ]; }
is_running() { [ "$(docker inspect -f '{{.State.Running}}' "$1" 2>/dev/null)" = true ]; }

# ---------------------------------------------------------------- images
# `timeout --foreground` keeps the child in this script's process group, so
# the signal scripts/check.sh (or Ctrl-C) sends to the group reaches docker
# too and the traps above run.
checkout_prune_images
log "building $hub_image (the first build downloads about 1 GB)"
timeout --foreground 1200 docker build -q -f deploy/hub/Dockerfile --target standard "${build_args[@]}" -t "$hub_image" . >/dev/null \
  || die "the hub image didn't build"
log "building $agent_image"
timeout --foreground 1200 docker build -q -f deploy/agent/Dockerfile "${build_args[@]}" -t "$agent_image" . >/dev/null \
  || die "the agent image didn't build"
log "image sizes: hub $(docker image inspect -f '{{.Size}}' "$hub_image" | awk '{printf "%.0f MB", $1/1e6}'), agent $(docker image inspect -f '{{.Size}}' "$agent_image" | awk '{printf "%.1f MB", $1/1e6}')"

# ----------------------------------------------- certificate and sample data
# The container user reads these, so the folders must be traversable.
tmp=$(mktemp -d)
chmod 755 "$tmp"
mkdir -p "$tmp/certs" "$tmp/data/sample/docs" "$tmp/data/backups"
chmod 755 "$tmp/certs" "$tmp/data" "$tmp/data/sample" "$tmp/data/sample/docs" "$tmp/data/backups"
# A throwaway CA and a server certificate it signed (a self-signed
# certificate that is its own CA can't be used as a server certificate), so
# the agent trusts it the way an operator's own CA is trusted: KEEPNET_CA_CERT.
mkdir -p "$tmp/ca"
{
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 \
    -subj "/CN=keepnet-check-ca" -addext "basicConstraints=critical,CA:TRUE" \
    -keyout "$tmp/ca/ca.key" -out "$tmp/certs/ca.pem" &&
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
    -subj "/CN=$hub" -keyout "$tmp/certs/key.pem" -out "$tmp/ca/leaf.csr" &&
  printf 'subjectAltName=DNS:%s\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n' "$hub" >"$tmp/ca/leaf.ext" &&
  openssl x509 -req -in "$tmp/ca/leaf.csr" -CA "$tmp/certs/ca.pem" -CAkey "$tmp/ca/ca.key" -CAcreateserial \
    -days 2 -extfile "$tmp/ca/leaf.ext" -out "$tmp/certs/cert.pem"
} >/dev/null 2>&1 || die "couldn't create the test certificates"
chmod 644 "$tmp/certs/"*.pem   # a throwaway key
echo "hello from the sample folder" >"$tmp/data/sample/hello-keepnet.txt"
echo "nested file" >"$tmp/data/sample/docs/nested.txt"
echo "a backup" >"$tmp/data/backups/backup.txt"
chmod 644 "$tmp/data/sample/hello-keepnet.txt" "$tmp/data/sample/docs/nested.txt" "$tmp/data/backups/backup.txt"

docker network create "$net" >/dev/null || die "couldn't create the docker network"
docker volume create "$hub_vol" >/dev/null
docker volume create "$agent_vol" >/dev/null

# ------------------------------------------------------------------- hub
log "creating the owner account"
printf '%s\n' "$password" | timeout --foreground 120 docker run --rm -i --name "$setpw" -v "$hub_vol":/data "$hub_image" \
  user set-password --username "$owner" --password-stdin >/dev/null 2>&1 \
  || die "keepnet-hub user set-password failed"

log "starting the hub with its own TLS"
docker run -d --name "$hub" --network "$net" -p 127.0.0.1::7340 \
  -v "$hub_vol":/data -v "$tmp/certs":/certs:ro \
  -e KEEPNET_PUBLIC_URL="https://$hub:7340" \
  -e KEEPNET_TLS_CERT=/certs/cert.pem -e KEEPNET_TLS_KEY=/certs/key.pem \
  --read-only --tmpfs /tmp:size=64m,mode=1777 --cap-drop ALL --security-opt no-new-privileges:true \
  --health-interval 3s --health-timeout 10s --health-retries 5 \
  "$hub_image" >/dev/null || die "couldn't start the hub"

port=$(docker port "$hub" 7340/tcp | head -n 1)
port=${port##*:}
[ -n "$port" ] || die "couldn't find the hub's published port"
base=https://$hub:$port
log "hub published on 127.0.0.1:$port (as $base through --resolve)"

# The cookie and CSRF header every browser API call needs.
api() {
  curl -sS --fail-with-body --max-time 20 \
    --cacert "$tmp/certs/ca.pem" --resolve "$hub:$port:127.0.0.1" \
    -b "$tmp/cookies" -c "$tmp/cookies" \
    -H 'x-keepnet-csrf: 1' -H 'content-type: application/json' "$@"
}

wait_until 120 "the hub to become healthy" is_healthy "$hub"
log "hub is healthy"

api "$base/api/v1/login" -d "{\"username\":\"$owner\",\"password\":\"$password\"}" >/dev/null \
  || die "signing in to the hub failed"
token=$(api "$base/api/v1/admin/join-tokens" -d "{\"node_name\":\"$node\"}" | sed -n 's/.*"token":"\([^"]*\)".*/\1/p')
[ -n "$token" ] || die "no join token came back"

# ----------------------------------------------------------------- agent
start_agent() {
  docker run -d --name "$agent" --network "$net" \
    -v "$agent_vol":/config -v "$tmp/certs":/certs:ro \
    -v "$tmp/data/sample":/data/sample -v "$tmp/data/backups":/data/backups:ro \
    -e KEEPNET_HUB_URL="https://$hub:7340" -e KEEPNET_JOIN_TOKEN="$token" \
    -e KEEPNET_CA_CERT=/certs/ca.pem \
    -e KEEPNET_READ_ONLY_PATHS=/data/backups -e KEEPNET_INDEX_ROOTS=/data \
    --read-only --cap-drop ALL --security-opt no-new-privileges:true \
    --health-interval 3s --health-timeout 10s --health-retries 5 \
    "$agent_image" >/dev/null
}

node_online() {
  api "$base/api/v1/nodes" | tr -d ' \n' | grep -q "\"name\":\"$node\",\"online\":true"
}
node_count() {
  api "$base/api/v1/nodes" | grep -o '"id"' | wc -l | tr -d ' '
}

log "starting the agent (enrolls from KEEPNET_HUB_URL and KEEPNET_JOIN_TOKEN)"
start_agent || die "couldn't start the agent"
wait_until 90 "node $node to come online" node_online
log "node $node is online"
[ "$(node_count)" = 1 ] || die "expected exactly one node, found $(node_count)"

listing=$(api -G "$base/api/v1/nodes/$node/list" --data-urlencode "path=/data/sample") \
  || die "listing /data/sample through the hub failed"
grep -q '"hello-keepnet.txt"' <<<"$listing" || die "hello-keepnet.txt isn't in the listing of /data/sample: $listing"
grep -q '"docs"' <<<"$listing" || die "the docs folder isn't in the listing of /data/sample: $listing"
log "listed /data/sample through the hub"
api -G "$base/api/v1/nodes/$node/list" --data-urlencode "path=/data/backups" | grep -q '"backup.txt"' \
  || die "the read-only mount /data/backups doesn't list"

wait_until 120 "the agent to become healthy" is_healthy "$agent"
log "agent is healthy"
is_healthy "$hub" || die "the hub stopped being healthy"

# --------------------------------------------------------------- restart
log "restarting the agent (the token variable is still set)"
docker restart -t 10 "$agent" >/dev/null || die "couldn't restart the agent"
wait_until 60 "the agent to be running after the restart" is_running "$agent"
wait_until 90 "node $node to come back online" node_online
[ "$(node_count)" = 1 ] || die "restart created a second node: $(node_count) nodes"
agent_log=$(docker logs "$agent" 2>&1)
grep -qi 'already enrolled' <<<"$agent_log" \
  || die "the agent's log doesn't say it was already enrolled after the restart"
wait_until 120 "the agent to be healthy after the restart" is_healthy "$agent"
log "agent reconnected without enrolling again"

failed=0
log "OK"
