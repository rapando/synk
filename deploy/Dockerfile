# syntax=docker/dockerfile:1.7
#
# synk-server image. Build from the repository root:
#   docker build -f deploy/Dockerfile -t synk-server:local .
# (or `just deploy-build`). Context filter: deploy/Dockerfile.dockerignore.
#
# Stages: `builder` compiles synk-server only; the final, default stage is a small
# Debian runtime running as an unprivileged user. `smoke-cli` (never built unless asked
# for with --target smoke-cli) packages synk-cli for the local smoke test only.

# Must equal `channel` in rust-toolchain.toml (checked below; the build fails otherwise).
ARG RUST_VERSION=1.99.1
# Debian release for both the build and the runtime image (same glibc).
ARG DEBIAN_RELEASE=trixie

FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS builder
ARG RUST_VERSION
# Use the image's toolchain; do not let rust-toolchain.toml pull the Android targets.
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION} \
    CARGO_TERM_COLOR=never
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
RUN pinned="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"; \
    if [ "$pinned" != "$RUST_VERSION" ]; then \
      echo "rust-toolchain.toml pins $pinned but RUST_VERSION is $RUST_VERSION" >&2; exit 1; \
    fi; \
    rustc --version
COPY crates crates
COPY server server
# Cache mounts keep the registry and target dir between builds (fast upgrades on the
# VM). `docker builder prune` drops them.
RUN --mount=type=cache,id=synk-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=synk-target-server,target=/src/target \
    cargo build --release --locked -p synk-server --bin synk-server \
 && install -D -m 0755 target/release/synk-server /out/synk-server

# --- Local smoke test only (just deploy-up-local). Not part of the server image. ---
FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS cli-builder
ARG RUST_VERSION
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION} \
    CARGO_TERM_COLOR=never
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY server server
RUN --mount=type=cache,id=synk-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=synk-target-cli,target=/src/target \
    cargo build --release --locked -p synk-cli --bin synk-cli \
 && install -D -m 0755 target/release/synk-cli /out/synk-cli

FROM debian:${DEBIAN_RELEASE}-slim AS smoke-cli
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl jq \
 && rm -rf /var/lib/apt/lists/*
COPY --from=cli-builder /out/synk-cli /usr/local/bin/synk-cli
ENTRYPOINT ["/bin/sh"]

# --- Runtime (default target) ---
FROM debian:${DEBIAN_RELEASE}-slim AS runtime
# ca-certificates: TLS to S3-compatible object storage. curl: the health check.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 synk \
 && useradd --system --uid 10001 --gid synk --home-dir /var/lib/synk \
      --shell /usr/sbin/nologin synk \
 && install -d -o synk -g synk -m 0700 /var/lib/synk /var/lib/synk/holds
COPY --from=builder /out/synk-server /usr/local/bin/synk-server
USER 10001:10001
WORKDIR /var/lib/synk
# Container defaults; docker-compose.yml sets the deployment values explicitly.
ENV SYNK_LISTEN_ADDR=0.0.0.0:8080 \
    SYNK_HOLD_FS_ROOT=/var/lib/synk/holds \
    SYNK_LOG_FORMAT=json
# 8080 API (proxy only), 3340 relay HTTP (proxy only), 7842/udp QUIC address discovery.
EXPOSE 8080 3340 7842/udp
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
  CMD ["curl", "-fsS", "-o", "/dev/null", "http://127.0.0.1:8080/healthz"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/synk-server"]
