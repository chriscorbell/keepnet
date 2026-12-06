#!/usr/bin/env bash
# Downloads the pdfium shared library used for PDF thumbnails into
# .dev/tools/pdfium (user level, git-ignored). scripts/dev.sh and the e2e runs
# pick it up from there through KEEPNET_PDFIUM_LIB.
#
#   scripts/fetch-pdfium.sh            download the pinned build for this machine
#   scripts/fetch-pdfium.sh --force    download again
#
# The pinned release and the SHA-256 of every archive come from the ARG lines
# at the top of deploy/hub/Dockerfile (the single place to update them), and the
# download is checked against that sum before it is unpacked. The container
# images fetch the musl build themselves; this is for running the hub straight
# from a checkout. Builds come from https://github.com/bblanchon/pdfium-binaries.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/.dev/tools/pdfium"
dockerfile="$root/deploy/hub/Dockerfile"
force=0
case "${1:-}" in
  --force) force=1 ;;
  "") ;;
  -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
  *) echo "unknown option: $1" >&2; exit 2 ;;
esac

# The value of `ARG <name>=<value>` in the Dockerfile.
dockerfile_arg() {
  local value
  value=$(sed -n "s/^ARG $1=//p" "$dockerfile" | head -n 1)
  [ -n "$value" ] || { echo "fetch-pdfium: $1 not found in $dockerfile" >&2; exit 1; }
  printf '%s\n' "$value"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

release=$(dockerfile_arg PDFIUM_RELEASE)

case "$(uname -s)" in
  Linux)
    os=linux
    lib=libpdfium.so
    # Alpine and other musl systems need the musl build. (`ldd --version`
    # prints to stderr and exits non-zero on musl, so don't pipe it under
    # pipefail.)
    ldd_out=$(ldd --version 2>&1 || true)
    case "$ldd_out" in *[Mm]usl*) os=linux-musl ;; esac
    if [ -e /etc/alpine-release ]; then os=linux-musl; fi
    ;;
  Darwin) os=mac; lib=libpdfium.dylib ;;
  *) echo "fetch-pdfium: unsupported OS $(uname -s)" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64|amd64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo "fetch-pdfium: unsupported CPU $(uname -m)" >&2; exit 1 ;;
esac

if [ "$force" = 0 ] && [ -f "$dest/lib/$lib" ]; then
  echo "fetch-pdfium: $dest/lib/$lib already exists (use --force to download again)"
  exit 0
fi

asset="pdfium-$os-$arch"
sum_name="PDFIUM_SHA256_$(printf '%s_%s' "$os" "$arch" | tr 'a-z-' 'A-Z_')"
expected=$(dockerfile_arg "$sum_name")
url="https://github.com/bblanchon/pdfium-binaries/releases/download/$release/$asset.tgz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "fetch-pdfium: downloading $asset ($release)"
curl -fsSL "$url" -o "$tmp/pdfium.tgz"
actual=$(sha256_of "$tmp/pdfium.tgz")
if [ "$actual" != "$expected" ]; then
  echo "fetch-pdfium: checksum mismatch for $asset.tgz" >&2
  echo "fetch-pdfium:   expected $expected ($sum_name in deploy/hub/Dockerfile)" >&2
  echo "fetch-pdfium:   got      $actual" >&2
  exit 1
fi
mkdir "$tmp/out"
tar -xzf "$tmp/pdfium.tgz" -C "$tmp/out"
[ -f "$tmp/out/lib/$lib" ] || { echo "fetch-pdfium: lib/$lib is missing from $asset" >&2; exit 1; }

rm -rf "$dest"
mkdir -p "$(dirname "$dest")"
mv "$tmp/out" "$dest"
echo "fetch-pdfium: installed $dest/lib/$lib"
echo "fetch-pdfium: scripts/dev.sh uses it automatically; otherwise set KEEPNET_PDFIUM_LIB=$dest/lib/$lib"
