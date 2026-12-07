# shellcheck shell=sh
# Sourced by the scripts that build docker images or share docker caches
# (check-previews.sh, check-containers.sh, preview-fixtures/*.sh).
#
# Several checkouts of this repository (git worktrees) can run those scripts
# on one machine, even at the same time, and their sources differ. Anything
# docker keeps between runs must therefore belong to one checkout:
#
#   - image tags get a suffix from checkout_key, so one checkout never runs
#     another's freshly built image;
#   - cargo build directories (in the shared cache volume, and the BuildKit
#     cache mounts in the Dockerfiles) are per checkout too, because cargo
#     decides freshness by file mtimes and would happily reuse a crate built
#     from another checkout's different source.
#
# Downloaded crates (the cargo registry) are content-addressed and stay shared.

# checkout_key <dir>: 12 hex digits from the real path of <dir>, stable for a
# checkout and different between checkouts.
checkout_key() {
  checkout_key_of "$(cd "$1" && pwd -P)"
}

# checkout_key_of <path>: the key of a checkout whose real path is <path>, as
# recorded (it needn't exist any more).
checkout_key_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$1" | sha256sum | cut -c1-12
  else
    printf '%s' "$1" | shasum -a 256 | cut -c1-12
  fi
}

# checkout_label <dir>: the `docker build` arguments that record which
# checkout an image was built from, for checkout_prune_images.
checkout_label() {
  printf '%s\n' --label "org.keepnet.checkout=$(cd "$1" && pwd -P)"
}

# checkout_gone <path>: true only when the checkout recorded at <path> (an
# absolute real path) surely no longer exists: nothing is there, but the folder
# that held it is, and it can be searched (so the answer isn't "no permission to
# look"). A deleted worktree leaves its parent folder behind; a missing parent
# may be an unmounted disk, so it counts as still there, like anything unclear.
checkout_gone() {
  case "$1" in /*) ;; *) return 1 ;; esac
  if [ -e "$1" ] || [ -L "$1" ]; then return 1; fi
  _cg_up=$(dirname "$1")
  [ -d "$_cg_up" ] && [ -x "$_cg_up" ] && [ -r "$_cg_up" ]
}

# checkout_prune_build_cache <key>: removes the BuildKit cache mounts the image
# builds keep for one checkout (the cargo target directories, id
# keepnet-hub-target-<key> and keepnet-agent-target-<key>, see the
# Dockerfiles' CARGO_CACHE_ID). Ones in use are kept by BuildKit itself.
checkout_prune_build_cache() {
  case "$1" in *[!0-9a-f]*|'') return 0 ;; esac
  docker builder prune -f --filter "description~=keepnet-(hub|agent)-target-$1" >/dev/null 2>&1 || true
}

# checkout_prune_images: removes what these scripts keep in docker for
# checkouts that no longer exist on this machine (deleted worktrees): the
# per-checkout image tags (keepnet-hub-tools-test:<key> from check-previews.sh
# and the preview fixtures, keepnet-hub:check-<key> and
# keepnet-agent:check-<key> from check-containers.sh; every one is built with
# checkout_label) and the build cache mounts of those checkouts. Only images
# these scripts labeled are looked at; anything else is left alone. Build
# cache mounts of any checkout that no build has used for 7 days go too (that
# catches checkouts whose images were removed before this cleaned the cache).
checkout_prune_images() {
  docker image ls --filter label=org.keepnet.checkout --format '{{.Repository}}:{{.Tag}}' 2>/dev/null |
    while read -r _ck_ref; do
      case "$_ck_ref" in *'<none>'*) continue ;; esac
      _ck_path=$(docker image inspect -f '{{index .Config.Labels "org.keepnet.checkout"}}' "$_ck_ref" 2>/dev/null) || continue
      if [ -n "$_ck_path" ] && checkout_gone "$_ck_path"; then
        docker image rm "$_ck_ref" >/dev/null 2>&1 || true
        checkout_prune_build_cache "$(checkout_key_of "$_ck_path")"
      fi
    done
  docker builder prune -f --filter until=168h \
    --filter 'description~=keepnet-(hub|agent)-target-' >/dev/null 2>&1 || true
}
