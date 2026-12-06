#!/usr/bin/env bash
# Runs the preview tests that need real tools (ffmpeg, libvips, ImageMagick,
# pdfium, LibreOffice) inside the deploy/hub/Dockerfile `tools-test` image,
# with KEEPNET_REQUIRE_TOOLS=1 so a missing tool fails instead of skipping.
#
#   scripts/check-previews.sh                  build the image, run every test
#   scripts/check-previews.sh -- <cargo args>  pass more to `cargo test`:
#
#     scripts/check-previews.sh -- thumbnails_                  tests whose name has "thumbnails_"
#     scripts/check-previews.sh -- --test previews thumbnails_  only the `previews` test file, filtered
#     scripts/check-previews.sh -- -- --nocapture               libtest options (after a second --)
#
# Without a `--test` argument both test files run (previews, previews_media).
# Anything before the first `--` is an error.
#
# Needs docker; without it the script says so and exits 0 (so scripts/check.sh
# still passes on a machine without docker). The tests run as your own user,
# the source tree is mounted read-only, and build output is cached in the
# docker volume keepnet-preview-test-cache. When /dev/dri has a render node it
# is passed through so hardware video encoding can be exercised; nothing
# requires it.
#
# Several checkouts (git worktrees) can use this at once: the image is tagged
# per checkout (keepnet-hub-tools-test:<key>, see scripts/lib/checkout.sh),
# and each checkout gets its own cargo build directory in the volume
# (/cache/targets/<key>; the downloaded crates in /cache/cargo are shared).
# A second run from the same checkout waits for the first. Build directories
# unused for 7 days are deleted, and so are tags of checkouts that are gone.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
# shellcheck source=scripts/lib/checkout.sh
. "$root/scripts/lib/checkout.sh"

extra=()
case "${1:-}" in
  "") ;;
  --) shift; extra=("$@") ;;
  -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
  *)
    echo "check-previews: unexpected argument '$1'; extra cargo test arguments go after --" >&2
    echo "check-previews: try: scripts/check-previews.sh -- thumbnails_   (or --help)" >&2
    exit 2
    ;;
esac

# Run both test files unless the caller picked one (or more) with --test.
targets=(--test previews --test previews_media)
for arg in ${extra[@]+"${extra[@]}"}; do
  [ "$arg" = "--" ] && break
  case "$arg" in --test|--test=*) targets=(); break ;; esac
done

if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  echo "check-previews: docker is not available; skipping the tool-dependent preview tests" >&2
  exit 0
fi

key=$(checkout_key "$root")
image=keepnet-hub-tools-test:$key
volume=keepnet-preview-test-cache
target=/cache/targets/$key
uid=$(id -u)
gid=$(id -g)
checkout_prune_images

echo "check-previews: building the tool image ($image; the first build downloads about 1 GB)" >&2
log=$(mktemp)
trap 'rm -f "$log"' EXIT
mapfile -t label < <(checkout_label "$root")
if ! docker build -f deploy/hub/Dockerfile --target tools-test "${label[@]}" -t "$image" . >"$log" 2>&1; then
  cat "$log" >&2
  echo "check-previews: image build failed" >&2
  exit 1
fi

# As root, before the tests: delete build directories no run has used for 7
# days (skipping any a run holds the lock of) and the single shared target
# directory older versions of this script used, once nothing has touched it
# for 7 days; then make sure the cache belongs to the user the tests run as (an
# older run as root, or one from another checkout, may have left files behind).
docker run --rm --user root -v "$volume":/cache --entrypoint sh "$image" -c '
  set -e
  mkdir -p /cache/targets
  for used in /cache/targets/*.used; do
    [ -e "$used" ] || continue
    dir=${used%.used}
    [ -n "$(find "$used" -mtime +7)" ] || continue
    exec 8>"$dir.lock"
    if flock -n 8; then rm -rf "$dir" "$used"; fi
    exec 8>&-
  done
  # (busybox find: -mtime, not -newermt; if find fails for any reason the
  # directory is kept)
  if [ -d /cache/target ]; then
    if recent=$(find /cache/target -maxdepth 3 -mtime -7 -print -quit) && [ -z "$recent" ]; then
      rm -rf /cache/target
    fi
  fi
  [ -z "$(find /cache ! -user '"$uid"' -print -quit)" ] || chown -R '"$uid:$gid"' /cache
'

run_args=(--rm --user "$uid:$gid" -e HOME=/tmp -e CARGO_TARGET_DIR="$target"
  -v "$root":/src:ro -v "$volume":/cache)

# Hardware video: pass /dev/dri and the groups that own its nodes.
shopt -s nullglob
nodes=(/dev/dri/renderD*)
shopt -u nullglob
if [ ${#nodes[@]} -gt 0 ]; then
  run_args+=(--device /dev/dri)
  for node in "${nodes[@]}"; do
    run_args+=(--group-add "$(stat -c %g "$node")")
  done
  hw="with /dev/dri (${nodes[*]##*/})"
else
  hw="without /dev/dri (software video paths only)"
fi

rm -f "$log"
echo "check-previews: running tests $hw" >&2
# The lock (held by cargo through the inherited descriptor) keeps a second run
# from this checkout out of the build directory until the first is done.
exec docker run "${run_args[@]}" "$image" sh -c '
  mkdir -p "$CARGO_TARGET_DIR"
  exec 9>"$CARGO_TARGET_DIR.lock"
  if ! flock -n 9; then
    echo "check-previews: another run from this checkout is using its build directory; waiting for it" >&2
    flock 9
  fi
  touch "$CARGO_TARGET_DIR.used"
  exec cargo test "$@"
' sh -p keepnet-hub --no-fail-fast ${targets[@]+"${targets[@]}"} ${extra[@]+"${extra[@]}"}
