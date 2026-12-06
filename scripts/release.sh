#!/usr/bin/env bash
# Builds the release artifacts into dist/ (git-ignored) with cargo-zigbuild, so
# one Linux machine produces every platform except macOS:
#
#   keepnet-agent-<version>-linux-x86_64        static musl
#   keepnet-agent-<version>-linux-aarch64       static musl
#   keepnet-agent-<version>-windows-x86_64.exe
#   keepnet-hub-<version>-linux-x86_64          dynamic glibc 2.28+ (so the hub
#   keepnet-hub-<version>-linux-aarch64         can dlopen libpdfium)
#   keepnet-web-<version>.tar.gz                the web UI (web/dist) and LICENSE
#   keepnet-deploy-<version>.tar.gz             the deploy/ folder (Compose files,
#                                               systemd, launchd and Windows
#                                               files) and LICENSE
#   LICENSE                                     the AGPL-3.0 text, next to the
#                                               bare binaries
#   SHA256SUMS
#
# macOS binaries need the Apple SDKs, so CI builds them (see
# .github/workflows/release.yml). The container images are built by CI too, or
# by hand (deploy/README.md).
#
# Set KEEPNET_SOURCE_URL to the repository's URL to bake it into the hub as
# the source link its web UI shows (AGPL-3.0); without it the hub has none
# unless its config sets `source_url`.
#
#   scripts/release.sh                    version from Cargo.toml
#   scripts/release.sh --version 0.2.0    name the files for another version
#   scripts/release.sh --skip-web         leave out the web bundle (no pnpm)
#
# Needs: rustup, zig, cargo-zigbuild, and pnpm (unless --skip-web). Missing
# Rust targets are added with `rustup target add` (user-level).
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

version=
skip_web=0
while [ $# -gt 0 ]; do
  case "$1" in
    --version) version=${2:?--version needs a value}; shift 2 ;;
    --skip-web) skip_web=1; shift ;;
    -h|--help) sed -n '2,31p' "$0"; exit 0 ;;
    *) echo "release: unknown argument '$1' (try --help)" >&2; exit 2 ;;
  esac
done

if [ -z "$version" ]; then
  # [workspace.package] version in the root Cargo.toml.
  version=$(awk '/^\[workspace.package\]/ {on=1; next} /^\[/ {on=0} on && /^version[ ]*=/ {gsub(/[" ]/, "", $0); sub(/^version=/, "", $0); print; exit}' Cargo.toml)
fi
[ -n "$version" ] || { echo "release: can't read the version from Cargo.toml (use --version)" >&2; exit 1; }

for tool in rustup cargo cargo-zigbuild zig; do
  command -v "$tool" >/dev/null || { echo "release: $tool not found" >&2; exit 1; }
done
if [ "$skip_web" = 0 ]; then
  command -v pnpm >/dev/null || { echo "release: pnpm not found (or use --skip-web)" >&2; exit 1; }
fi

dist=$root/dist
rm -rf "$dist"
mkdir -p "$dist"

# The Rust targets, as `<target>[.glibc]`: the part after a dot is zigbuild's
# glibc floor, not part of the target name.
agent_targets=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-gnu)
hub_targets=(x86_64-unknown-linux-gnu.2.28 aarch64-unknown-linux-gnu.2.28)

installed=$(rustup target list --installed)
for t in "${agent_targets[@]}" "${hub_targets[@]}"; do
  t=${t%%.[0-9]*}
  grep -qx "$t" <<<"$installed" || { echo "release: rustup target add $t"; rustup target add "$t"; }
done

# The agent and hub report this version (`keepnet-agent version`, the hub's
# session and web UI). Cargo's version has no prerelease suffix (0.1.0 for
# v0.1.0-rc2), so the build reads KEEPNET_VERSION instead (keepnet_proto::VERSION).
export KEEPNET_VERSION=$version

# A separate target dir keeps release builds from disturbing a dev build.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/release-build}

build() { # build <package> <target[.glibc]> <binary name> <artifact name>
  local pkg=$1 target=$2 bin=$3 out=$4 dir=${2%%.[0-9]*}
  echo "release: building $out" >&2
  cargo zigbuild --release --locked -p "$pkg" --target "$target"
  install -m 0755 "$CARGO_TARGET_DIR/$dir/release/$bin" "$dist/$out"
}

build keepnet-agent x86_64-unknown-linux-musl keepnet-agent "keepnet-agent-$version-linux-x86_64"
build keepnet-agent aarch64-unknown-linux-musl keepnet-agent "keepnet-agent-$version-linux-aarch64"
build keepnet-agent x86_64-pc-windows-gnu keepnet-agent.exe "keepnet-agent-$version-windows-x86_64.exe"
build keepnet-hub x86_64-unknown-linux-gnu.2.28 keepnet-hub "keepnet-hub-$version-linux-x86_64"
build keepnet-hub aarch64-unknown-linux-gnu.2.28 keepnet-hub "keepnet-hub-$version-linux-aarch64"

if [ "$skip_web" = 0 ]; then
  echo "release: building the web UI" >&2
  pnpm -C web install --frozen-lockfile
  pnpm -C web build
  # The folder inside the archive is `web/`, so `tar -xzf ... -C <dir>` gives
  # <dir>/web, the hub's ui_dir.
  # LICENSE sits at the archive root, next to web/.
  tar -czf "$dist/keepnet-web-$version.tar.gz" --owner=0 --group=0 --numeric-owner \
    --transform 's,^web/dist,web,' -C "$root" web/dist LICENSE
fi

# The deployment files for setups without a checkout of the repository: the
# Compose examples and the service files. The folder inside the archive is
# `deploy/`, with LICENSE beside it.
tar -czf "$dist/keepnet-deploy-$version.tar.gz" --owner=0 --group=0 --numeric-owner \
  --sort=name -C "$root" deploy LICENSE

# The license text on its own, next to the bare binaries.
install -m 0644 "$root/LICENSE" "$dist/LICENSE"

(cd "$dist" && sha256sum -- * >SHA256SUMS)

echo
printf '%-52s %10s\n' artifact size
for f in "$dist"/*; do
  printf '%-52s %10s\n' "${f##*/}" "$(du -h "$f" | cut -f1)"
done
echo
echo "release: $version -> $dist (verify with: cd dist && sha256sum -c SHA256SUMS)"
