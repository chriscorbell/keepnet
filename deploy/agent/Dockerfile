# syntax=docker/dockerfile:1
# Keepnet agent image: a static musl binary on `scratch`, for machines where
# you'd rather run the agent as a container than install it (storage
# appliances, servers). Build from the repository root:
#
#   docker build -f deploy/agent/Dockerfile -t keepnet-agent .
#
# Multi-architecture images are built natively on each architecture and
# merged (see .github/workflows/release.yml); a plain `docker build` builds
# for the machine it runs on. With buildx the same file works for
# `--platform linux/amd64,linux/arm64` (that compiles under QEMU, so slowly).
#
# The image holds the binary, the CA bundle, the license text and two empty
# folders:
#   /config  the agent's config file and credential (a volume; mode 1777 so a
#            named volume works for whatever user the container runs as)
#   /data    where you mount the folders to serve (/data/<name>)
# It runs as uid/gid 10001 unless you pass `user:`/`--user`. There's no shell
# in it; use `docker logs` and `docker inspect` to see what it's doing.

ARG ALPINE_VERSION=3.23
ARG RUST_VERSION=1.100

# ----------------------------------------------------------------- build
FROM rust:${RUST_VERSION}-alpine${ALPINE_VERSION} AS build
# ca-certificates: copied into the final image for the TLS roots. binutils:
# readelf, for the static-linking check below.
RUN apk add --no-cache musl-dev ca-certificates binutils
# Alpine's Rust targets musl and links it statically by default; the check
# below fails the build if that ever stops being true (a static binary has no
# dynamic loader and no shared-library dependencies; `ldd` can't tell, it
# prints the loader line for a static-pie binary too).
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# The build directory is cached between builds. cargo decides freshness by
# file mtimes, which COPY keeps, so a cache shared by different checkouts could
# hand one checkout crates built from another's source: scripts that build
# from several checkouts pass a per-checkout CARGO_CACHE_ID (see
# scripts/lib/checkout.sh). A plain `docker build` uses the default one.
ARG CARGO_CACHE_ID=default
# Passed to the build as KEEPNET_SOURCE_URL, the same as for the hub (the agent
# doesn't read it); empty means none.
ARG SOURCE=
# The version the agent reports (keepnet_proto::VERSION), prerelease suffix
# included; empty means the crate version.
ARG VERSION=
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,id=keepnet-agent-target-${CARGO_CACHE_ID},target=/src/target,sharing=locked \
    KEEPNET_SOURCE_URL="${SOURCE}" KEEPNET_VERSION="${VERSION}" cargo build --release -p keepnet-agent --locked && \
    install -D target/release/keepnet-agent /out/keepnet-agent && \
    if readelf -l /out/keepnet-agent | grep -q INTERP || readelf -d /out/keepnet-agent 2>/dev/null | grep -q NEEDED; then \
      echo "keepnet-agent is not statically linked:" >&2; readelf -d /out/keepnet-agent >&2; exit 1; \
    fi && \
    mkdir -p /out/config /out/data /out/etc/ssl/certs && chmod 1777 /out/config && chmod 0755 /out/data && \
    cp /etc/ssl/certs/ca-certificates.crt /out/etc/ssl/certs/
COPY LICENSE /out/usr/share/licenses/keepnet/LICENSE

# ----------------------------------------------------------------- final
FROM scratch
ARG VERSION=dev
# Set --build-arg SOURCE=<repository URL> to record where the image came from.
ARG SOURCE=
LABEL org.opencontainers.image.title="Keepnet agent" \
      org.opencontainers.image.description="Keepnet agent: serves a machine's files to a Keepnet hub" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="${SOURCE}" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
# /out is the whole file system: the binary, the CA bundle, the license, and /config
# (mode 1777) and /data, which a COPY of the folder itself would recreate with
# default permissions.
COPY --from=build /out/ /
ENV KEEPNET_AGENT_CONFIG=/config/keepnet/agent.toml \
    HOME=/config
USER 10001:10001
VOLUME /config
HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 \
    CMD ["/keepnet-agent", "healthcheck"]
ENTRYPOINT ["/keepnet-agent"]
CMD ["run"]
