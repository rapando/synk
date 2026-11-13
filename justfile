# Synk task runner. `just --list` shows everything.

set shell := ["bash", "-euo", "pipefail", "-c"]

app := "app"

default:
    @just --list

# Everything CI runs, except the codegen-is-clean check (see codegen-check).
check: fmt-check lint test

# Format Rust and Dart sources in place.
fmt:
    cargo fmt --all
    cd {{app}} && dart format lib test

# Fail if anything is not formatted.
fmt-check:
    cargo fmt --all -- --check
    cd {{app}} && dart format --output=none --set-exit-if-changed lib test

# Clippy (warnings are errors) and flutter analyze.
lint:
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cd {{app}} && flutter analyze

# Rust and Flutter tests.
test:
    cargo test --workspace --locked
    cd {{app}} && flutter test

# Server integration tests against a throwaway PostgreSQL container (needs Docker;
# fails rather than skips when Docker is not running).
test-server:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! docker info >/dev/null 2>&1; then
        echo "Docker is not running (start Docker Desktop: open -a Docker)." >&2
        exit 1
    fi
    cid="$(docker run -d --rm --label synk-server-test=1 -e POSTGRES_PASSWORD=synk -p 127.0.0.1::5432 postgres:17-alpine)"
    trap 'docker rm -f "$cid" >/dev/null 2>&1 || true' EXIT
    port="$(docker port "$cid" 5432/tcp | head -n1 | sed 's/.*://')"
    for _ in $(seq 1 180); do
        docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
        sleep 0.5
    done
    SYNK_TEST_REQUIRE_DB=1 \
    SYNK_TEST_DATABASE_URL="postgres://postgres:synk@127.0.0.1:${port}/postgres" \
        cargo test -p synk-server --locked

# Engine <-> server integration tests (task 22: register, invites, presence, transfers
# direct and through the server's relay, rotation, restarts) against a throwaway
# PostgreSQL container (needs Docker; fails rather than skips when Docker is not running).
test-link:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! docker info >/dev/null 2>&1; then
        echo "Docker is not running (start Docker Desktop: open -a Docker)." >&2
        exit 1
    fi
    cid="$(docker run -d --rm --label synk-link-test=1 -e POSTGRES_PASSWORD=synk -p 127.0.0.1::5432 postgres:17-alpine)"
    trap 'docker rm -f "$cid" >/dev/null 2>&1 || true' EXIT
    port="$(docker port "$cid" 5432/tcp | head -n1 | sed 's/.*://')"
    for _ in $(seq 1 180); do
        docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
        sleep 0.5
    done
    SYNK_TEST_REQUIRE_DB=1 \
    SYNK_TEST_DATABASE_URL="postgres://postgres:synk@127.0.0.1:${port}/postgres" \
        cargo test -p synk-link-tests --locked

# Engine large-file test (multi-GB sparse file, release mode). Needs that much free
# disk for the received copy; `SYNK_LARGE_TEST_GIB=1 just test-large` for 1 GiB.
test-large:
    cargo test --release --locked -p synk-core -- --ignored --nocapture

# Regenerate the Dart <-> Rust bindings (crates/synk-ffi <-> app/lib/src/rust).
codegen:
    cd {{app}} && flutter_rust_bridge_codegen generate

# Regenerate bindings and fail if the checked-in ones were stale.
codegen-check:
    #!/usr/bin/env bash
    set -euo pipefail
    snap="$(mktemp -d)"
    trap 'rm -rf "$snap"' EXIT
    cp crates/synk-ffi/src/frb_generated.rs "$snap/"
    cp -R {{app}}/lib/src/rust "$snap/dart"
    just codegen
    diff -u "$snap/frb_generated.rs" crates/synk-ffi/src/frb_generated.rs
    diff -ru "$snap/dart" {{app}}/lib/src/rust
    echo "Generated bindings are up to date."

# Run the macOS app (needs full Xcode).
run-macos:
    cd {{app}} && flutter run -d macos

# Build a debug APK (Rust library built for each Android ABI by cargokit).
build-android:
    cd {{app}} && flutter build apk --debug
    @echo "APK: {{app}}/build/app/outputs/flutter-apk/app-debug.apk"

# Run the terminal driver, e.g. `just cli` or `just cli --help`.
cli *args:
    cargo run --quiet -p synk-cli -- {{args}}

# --- Network test harness (tests/net; Docker + Python 3.11; see tests/net/README.md) ---

# Build the harness image (Linux synk-cli + synk-server) from committed HEAD;
# `just net-build worktree` for uncommitted changes, or any git revision.
net-build src="head":
    python3 tests/net/synknet.py build --src {{src}}

# Prove the shaper enforces each profile (ping + iperf3 through the router).
net-calibrate *args:
    python3 tests/net/synknet.py calibrate {{args}}

# CI smoke: lan and 4g × 8 MiB × direct and relayed, one run each (builds if needed).
net-smoke *args:
    python3 tests/net/synknet.py smoke --build {{args}}

# Profile × payload × route matrix, medians of 3 runs (e.g. `--scale 1/16 --max-secs 20`).
net-run *args:
    python3 tests/net/synknet.py run {{args}}

# Fault-injection cases 1-8 (e.g. `just net-faults --cases 2,3`).
net-faults *args:
    python3 tests/net/synknet.py faults {{args}}

# Compare two results (directories or results.json); exits 1 on any regression.
net-compare a b *args:
    python3 tests/net/synknet.py compare {{a}} {{b}} {{args}}

# Stop the harness topology.
net-down:
    python3 tests/net/synknet.py down

# Remove everything the harness created: topology, volumes, images, build cache.
net-clean:
    python3 tests/net/synknet.py clean

# Build the synk-server container image (deploy/Dockerfile; server only).
deploy-build tag="synk-server:local":
    docker build -f deploy/Dockerfile -t {{tag}} .

# Host ports 18080/18443 TCP and 17842 UDP; Caddy's local CA, SeaweedFS as the S3
# store. Stop with `just deploy-down-local`.
# Bring the deploy/ stack up locally (synk.internal) and smoke-test it through the proxy.
deploy-up-local:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! docker info >/dev/null 2>&1; then
        echo "Docker is not running (start Docker Desktop: open -a Docker)." >&2
        exit 1
    fi
    cd deploy
    dc() { docker compose -f docker-compose.yml -f docker-compose.local.yml \
        --env-file local/local.env --profile s3local "$@"; }
    dc up -d --build --wait
    dc --profile smoke build smoke
    out="$(mktemp)"
    trap 'rm -f "$out"' EXIT
    dc --profile smoke run --rm -T smoke 2>&1 | tee "$out"
    grep -q '^SMOKE OK$' "$out" || { echo "Smoke test failed." >&2; exit 1; }
    echo "Local stack is up: https://api.synk.internal:18443 (Caddy local CA)."

# Stop the local stack and delete its volumes (database, certificates, held files).
deploy-down-local:
    #!/usr/bin/env bash
    set -euo pipefail
    cd deploy
    docker compose -f docker-compose.yml -f docker-compose.local.yml \
        --env-file local/local.env --profile s3local --profile smoke \
        down --volumes --remove-orphans
    rm -rf local/backups
