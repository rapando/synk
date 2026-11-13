# syntax=docker/dockerfile:1.7
#
# Network test harness image (tests/net). One image for every role in the topology:
# sender, receiver, router, and the Synk server. Built by `just net-build`
# (tests/net/synknet.py build), which prepares the build context:
#
#   src/   the Cargo workspace from a git revision (default HEAD, `git archive`) or the
#          working tree (`--src worktree`)
#   bin/   the harness scripts from tests/net/docker/bin
#
# Cache mounts (ids synk-net-*) keep the cargo registry and target directory between
# builds; `just net-clean` removes them together with the images.

# Must equal `channel` in rust-toolchain.toml (checked below).
ARG RUST_VERSION=1.99.1
# Same Debian release for the build and the runtime (same glibc).
ARG DEBIAN_RELEASE=trixie

FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS builder
ARG RUST_VERSION
# Parallel rustc jobs; empty = cargo's default (one per CPU). Lower it on small VMs.
ARG CARGO_JOBS=
# Use the image's toolchain; do not let rust-toolchain.toml pull the Android targets.
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION} \
    CARGO_TERM_COLOR=never
WORKDIR /src
COPY src/ ./
RUN pinned="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"; \
    if [ "$pinned" != "$RUST_VERSION" ]; then \
      echo "rust-toolchain.toml pins $pinned but RUST_VERSION is $RUST_VERSION" >&2; exit 1; \
    fi
# The workspace's release profile (thin LTO, one codegen unit): what ships.
RUN --mount=type=cache,id=synk-net-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=synk-net-target,target=/src/target \
    cargo build --release --locked ${CARGO_JOBS:+--jobs $CARGO_JOBS} \
      -p synk-cli --bin synk-cli -p synk-server --bin synk-server \
 && install -D -m 0755 target/release/synk-cli /out/synk-cli \
 && install -D -m 0755 target/release/synk-server /out/synk-server

FROM debian:${DEBIAN_RELEASE}-slim AS runtime
# iproute2 (ip, tc + netem), nftables (UDP block for the relayed route), ethtool
# (offloads off on the router), procps (pkill), time (GNU time: peak RSS and CPU),
# iperf3 + iputils-ping (calibration), ca-certificates (none needed today; cheap).
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      iproute2 nftables ethtool procps time iperf3 iputils-ping ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 synk \
 && useradd --system --uid 10001 --gid synk --home-dir /work --shell /usr/sbin/nologin synk \
 && install -d -o synk -g synk -m 0755 /work
COPY --from=builder /out/ /usr/local/bin/
COPY --chmod=0755 bin/ /usr/local/bin/
ENV LANG=C.UTF-8
LABEL synk-net=1
CMD ["sleep", "infinity"]
