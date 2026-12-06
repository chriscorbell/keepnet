# syntax=docker/dockerfile:1
# Keepnet hub images. Build from the repository root:
#
#   docker build -f deploy/hub/Dockerfile --target standard -t keepnet-hub .
#   docker build -f deploy/hub/Dockerfile --target full     -t keepnet-hub:full .
#
# `standard` is the last stage, so a build without --target gives `standard`
# too; say it anyway.
#
# Targets:
#   standard    the hub with ffmpeg, libvips (+ HEIF), ImageMagick (+ libraw)
#               and pdfium: every preview except Office documents
#   full        standard + LibreOffice (Writer, Calc, Impress) and fonts, for
#               Word, Excel, PowerPoint and OpenDocument previews
#   tools       the preview tools alone (no hub); the base of the targets above
#   tools-test  tools + LibreOffice + the Rust toolchain, to run the
#               tool-dependent tests (scripts/check-previews.sh)
#
# The image uses tini as its entrypoint, so converters that outlive a request
# are reaped; no `docker run --init` needed.
#
# Multi-architecture images are built natively on each architecture and merged
# (see .github/workflows/release.yml); the pdfium download and the build pick
# the right architecture from TARGETARCH.

ARG ALPINE_VERSION=3.23
ARG RUST_VERSION=1.100
ARG NODE_VERSION=22
ARG PNPM_VERSION=12.26.0
# pdfium build from https://github.com/bblanchon/pdfium-binaries and the
# SHA-256 of each archive (checked before anything is unpacked). The images use
# the musl ones; scripts/fetch-pdfium.sh reads this whole table, so it is the one
# place to update: set the release, then the sums from that release's assets.
ARG PDFIUM_RELEASE=chromium/8193
ARG PDFIUM_SHA256_LINUX_MUSL_X64=9e99b29db7d665e0f437bd3757f5c1c5d927bd730f0cb7b34fe33d541f7c6c08
ARG PDFIUM_SHA256_LINUX_MUSL_ARM64=01893124efc5a9e6d8a56666937c4df59a7030d4858e10c03d2cc7e137b50b1a
ARG PDFIUM_SHA256_LINUX_X64=36c4e0662cd8189e43a67632dc39ed895ff80d68d51213058f17cc2d186845d3
ARG PDFIUM_SHA256_LINUX_ARM64=b1277515589da87eff56325f56cbd2cf1c7e5a0cf9ab5ef82af46f3690d36792
ARG PDFIUM_SHA256_MAC_X64=01d8ffa1fb48a26ce0a397a10f2e2190be2dafeac66342521e57c9752a4e7cf0
ARG PDFIUM_SHA256_MAC_ARM64=c300f2e27aa33b08d68ca0170491a0d99197eea932f63b817d57745d0ab22ca0

ARG TOOL_PACKAGES="ffmpeg vips-tools vips-heif imagemagick imagemagick-raw font-dejavu ca-certificates"
ARG OFFICE_PACKAGES="libreoffice-writer libreoffice-calc libreoffice-impress font-liberation"
# VAAPI drivers (x86_64 only): iHD for Intel Gen 8+, i965 for older Intel,
# Mesa's gallium driver for AMD. It pulls in LLVM (about 200 MB); build with
# --build-arg HW_PACKAGES="intel-media-driver libva-intel-driver" for an
# Intel-only image, or --build-arg HW_PACKAGES="" for none.
ARG HW_PACKAGES="intel-media-driver libva-intel-driver mesa-va-gallium"

# ---------------------------------------------------------------- pdfium
FROM alpine:${ALPINE_VERSION} AS pdfium
ARG PDFIUM_RELEASE
ARG PDFIUM_SHA256_LINUX_MUSL_X64
ARG PDFIUM_SHA256_LINUX_MUSL_ARM64
ARG TARGETARCH
# TARGETARCH is only set by BuildKit; fall back to the machine's own arch.
RUN apk add --no-cache curl && \
    case "${TARGETARCH:-$(uname -m)}" in \
      amd64|x86_64)  arch=x64;   sha256="$PDFIUM_SHA256_LINUX_MUSL_X64" ;; \
      arm64|aarch64) arch=arm64; sha256="$PDFIUM_SHA256_LINUX_MUSL_ARM64" ;; \
      *) echo "unsupported arch ${TARGETARCH:-$(uname -m)}" >&2; exit 1 ;; \
    esac && \
    curl -fsSL -o /tmp/pdfium.tgz \
      "https://github.com/bblanchon/pdfium-binaries/releases/download/${PDFIUM_RELEASE}/pdfium-linux-musl-${arch}.tgz" && \
    echo "${sha256}  /tmp/pdfium.tgz" | sha256sum -c - && \
    mkdir -p /opt/pdfium && \
    tar -xzf /tmp/pdfium.tgz -C /opt/pdfium && \
    rm /tmp/pdfium.tgz

# ----------------------------------------------------------------- tools
FROM alpine:${ALPINE_VERSION} AS tools
ARG TOOL_PACKAGES
ARG HW_PACKAGES
ARG TARGETARCH
RUN apk add --no-cache ${TOOL_PACKAGES} tini && \
    case "${TARGETARCH:-$(uname -m)}" in \
      amd64|x86_64) if [ -n "$HW_PACKAGES" ]; then apk add --no-cache ${HW_PACKAGES}; fi ;; \
    esac
COPY --from=pdfium /opt/pdfium/lib/libpdfium.so /usr/lib/libpdfium.so
COPY deploy/hub/imagemagick-policy.xml /etc/ImageMagick-7/policy.xml

# ------------------------------------------------------------ tools-test
FROM rust:${RUST_VERSION}-alpine${ALPINE_VERSION} AS tools-test
ARG TOOL_PACKAGES
ARG OFFICE_PACKAGES
ARG HW_PACKAGES
ARG TARGETARCH
RUN apk add --no-cache musl-dev ${TOOL_PACKAGES} ${OFFICE_PACKAGES} && \
    case "${TARGETARCH:-$(uname -m)}" in \
      amd64|x86_64) if [ -n "$HW_PACKAGES" ]; then apk add --no-cache ${HW_PACKAGES}; fi ;; \
    esac
COPY --from=pdfium /opt/pdfium/lib/libpdfium.so /usr/lib/libpdfium.so
COPY deploy/hub/imagemagick-policy.xml /etc/ImageMagick-7/policy.xml
# Dynamic musl linking: a static binary can't dlopen libpdfium.
ENV KEEPNET_REQUIRE_TOOLS=1 \
    RUSTFLAGS="-C target-feature=-crt-static" \
    CARGO_TARGET_DIR=/cache/targets/default \
    CARGO_HOME=/cache/cargo
WORKDIR /src

# ------------------------------------------------------------------- web
FROM node:${NODE_VERSION}-alpine AS web
ARG PNPM_VERSION
RUN corepack enable && corepack prepare "pnpm@${PNPM_VERSION}" --activate
WORKDIR /src
COPY web/package.json web/pnpm-lock.yaml web/
RUN --mount=type=cache,target=/root/.local/share/pnpm/store \
    pnpm -C web install --frozen-lockfile
COPY web web
RUN pnpm -C web build

# ----------------------------------------------------------------- build
FROM rust:${RUST_VERSION}-alpine${ALPINE_VERSION} AS build
RUN apk add --no-cache musl-dev
# libpdfium is loaded at run time (dlopen), which a fully static musl binary
# can't do, so link the C library dynamically.
ENV RUSTFLAGS="-C target-feature=-crt-static"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# The build directory is cached between builds. cargo decides freshness by
# file mtimes, which COPY keeps, so a cache shared by different checkouts could
# hand one checkout crates built from another's source: scripts that build
# from several checkouts pass a per-checkout CARGO_CACHE_ID (see
# scripts/lib/checkout.sh). A plain `docker build` uses the default one.
ARG CARGO_CACHE_ID=default
# The repository URL the hub's web UI links to as its source (AGPL-3.0). The
# hub reads KEEPNET_SOURCE_URL when it is compiled; empty means none.
ARG SOURCE=
# The version the hub reports (keepnet_proto::VERSION), prerelease suffix
# included; empty means the crate version.
ARG VERSION=
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,id=keepnet-hub-target-${CARGO_CACHE_ID},target=/src/target,sharing=locked \
    KEEPNET_SOURCE_URL="${SOURCE}" KEEPNET_VERSION="${VERSION}" cargo build --release -p keepnet-hub --locked && \
    install -D target/release/keepnet-hub /out/keepnet-hub

# ------------------------------------------------------------- hub-base
# The hub on top of the tools. `full` and `standard` both start here;
# `standard` is declared last so it is also what a build without --target gives.
FROM tools AS hub-base
ARG VERSION=dev
# Set --build-arg SOURCE=<repository URL> to record where the image came from.
ARG SOURCE=
LABEL org.opencontainers.image.title="Keepnet hub" \
      org.opencontainers.image.description="Keepnet hub: one web interface for the files on all your machines" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="${SOURCE}" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
# uid/gid 10001, no login shell. `USER keepnet` (without a group) below also
# loads its supplementary groups, so the video group (the card* nodes under
# /dev/dri) works; the render nodes belong to a host-specific GID, so add that
# one with --group-add / group_add (see docs/previews.md).
RUN addgroup -g 10001 keepnet && \
    adduser -D -H -u 10001 -G keepnet -h /data -s /sbin/nologin keepnet && \
    addgroup keepnet video && \
    mkdir -p /data /usr/share/keepnet && chown keepnet:keepnet /data
COPY --from=build /out/keepnet-hub /usr/local/bin/keepnet-hub
COPY --from=web /src/web/dist /usr/share/keepnet/web
COPY LICENSE /usr/share/licenses/keepnet/LICENSE
ENV KEEPNET_DATA_DIR=/data \
    KEEPNET_LISTEN=0.0.0.0:7340 \
    KEEPNET_UI_DIR=/usr/share/keepnet/web \
    KEEPNET_PDFIUM_LIB=/usr/lib/libpdfium.so \
    HOME=/data
USER keepnet
WORKDIR /data
VOLUME /data
EXPOSE 7340
# `keepnet-hub healthcheck` reads the same settings as `serve` (listen port,
# KEEPNET_TLS_CERT/KEEPNET_TLS_KEY) and probes the loopback address over HTTP
# or, with the hub's own TLS on, HTTPS (without verifying the certificate), so
# it works either way.
HEALTHCHECK --interval=30s --timeout=10s --start-period=20s --retries=3 \
    CMD ["keepnet-hub", "healthcheck"]
# SIGTERM (the default) stops the hub gracefully; tini passes it on.
STOPSIGNAL SIGTERM
ENTRYPOINT ["/sbin/tini", "--", "keepnet-hub"]
CMD ["serve"]

# ------------------------------------------------------------------ full
FROM hub-base AS full
ARG OFFICE_PACKAGES
USER root
RUN apk add --no-cache ${OFFICE_PACKAGES}
USER keepnet

# -------------------------------------------------------------- standard
# Last on purpose: the default target.
FROM hub-base AS standard
