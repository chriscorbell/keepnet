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
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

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

image=keepnet-hub-tools-test
volume=keepnet-preview-test-cache
uid=$(id -u)
gid=$(id -g)

echo "check-previews: building the tool image ($image; the first build downloads about 1 GB)" >&2
log=$(mktemp)
trap 'rm -f "$log"' EXIT
if ! docker build -f deploy/hub/Dockerfile --target tools-test -t "$image" . >"$log" 2>&1; then
  cat "$log" >&2
  echo "check-previews: image build failed" >&2
  exit 1
fi

# Everything in the cache volume must belong to the user the tests run as (an
# older run as root, or one from another checkout, may have left files behind).
docker run --rm --user root -v "$volume":/cache --entrypoint sh "$image" \
  -c "mkdir -p /cache && [ -z \"\$(find /cache ! -user $uid -print -quit)\" ] || chown -R $uid:$gid /cache"

run_args=(--rm --user "$uid:$gid" -e HOME=/tmp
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
exec docker run "${run_args[@]}" "$image" \
  cargo test -p keepnet-hub --no-fail-fast ${targets[@]+"${targets[@]}"} ${extra[@]+"${extra[@]}"}
