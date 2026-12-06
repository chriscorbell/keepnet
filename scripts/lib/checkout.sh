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
  _ck_real=$(cd "$1" && pwd -P)
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$_ck_real" | sha256sum | cut -c1-12
  else
    printf '%s' "$_ck_real" | shasum -a 256 | cut -c1-12
  fi
}

# checkout_label <dir>: the `docker build` arguments that record which
# checkout an image was built from, for checkout_prune_images.
checkout_label() {
  printf '%s\n' --label "org.keepnet.checkout=$(cd "$1" && pwd -P)"
}

# checkout_prune_images: removes the per-checkout image tags whose checkout no
# longer exists on this machine (a deleted worktree). Only images these
# scripts labeled are looked at; anything else is left alone.
checkout_prune_images() {
  docker image ls --filter label=org.keepnet.checkout --format '{{.Repository}}:{{.Tag}}' 2>/dev/null |
    while read -r _ck_ref; do
      case "$_ck_ref" in *'<none>'*) continue ;; esac
      _ck_path=$(docker image inspect -f '{{index .Config.Labels "org.keepnet.checkout"}}' "$_ck_ref" 2>/dev/null) || continue
      if [ -n "$_ck_path" ] && [ ! -d "$_ck_path" ]; then
        docker image rm "$_ck_ref" >/dev/null 2>&1 || true
      fi
    done
}
