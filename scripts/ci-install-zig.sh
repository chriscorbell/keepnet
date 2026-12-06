#!/usr/bin/env bash
# Installs zig for cargo-zigbuild on a GitHub Actions Linux x86_64 runner and
# puts it on the PATH of the later steps. Used by the CI and release workflows.
#
# It takes zig from the ziglang wheel on PyPI, which the Zig project publishes:
# ziglang.org asks CI not to download from it, and mlugg/setup-zig still runs on
# the deprecated Node 20. Bump the version and the wheel's SHA-256 together
# (https://pypi.org/project/ziglang/#files).
set -euo pipefail

ZIG_VERSION=0.17.1
WHEEL_SHA256=ea6cc5d87b033cf0aedfbc8f9549a908cae6c50ac31f1698188fa48a74524b54
WHEEL=ziglang-$ZIG_VERSION-py3-none-manylinux_2_12_x86_64.manylinux2010_x86_64.musllinux_1_1_x86_64.whl

if [ "$(uname -s)/$(uname -m)" != Linux/x86_64 ]; then
  echo "error: ci-install-zig.sh only knows the Linux x86_64 wheel" >&2
  exit 1
fi

dest=${RUNNER_TEMP:?}/zig
rm -rf "$dest" && mkdir -p "$dest"
curl -fsSL --retry 3 -o "$dest/zig.whl" "https://files.pythonhosted.org/packages/py3/z/ziglang/$WHEEL"
echo "$WHEEL_SHA256  $dest/zig.whl" | sha256sum -c --quiet -
unzip -q "$dest/zig.whl" 'ziglang/*' -d "$dest"
chmod +x "$dest/ziglang/zig"
echo "zig $("$dest/ziglang/zig" version)"
echo "$dest/ziglang" >>"${GITHUB_PATH:?}"
