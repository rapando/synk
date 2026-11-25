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
    cd {{app}} && dart format lib test test_native integration_test

# Fail if anything is not formatted.
fmt-check:
    cargo fmt --all -- --check
    cd {{app}} && dart format --output=none --set-exit-if-changed lib test test_native integration_test

# Clippy (warnings are errors) and flutter analyze.
lint:
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cd {{app}} && flutter analyze

# Rust and Flutter tests.
test:
    cargo test --workspace --locked
    cd {{app}} && flutter test

# Guest page end to end in node: the real Rust listener (loopback) and the page's transport
# and worker, no browser. Builds the listener example first.
test-guest-page:
    node crates/synk-core/guest-page/test/run.mjs

# Rebuilds the guest page's WebAssembly module and records its sha256 (the .wasm is
# committed; run only when crates/synk-guest-wasm changes).
build-guest-wasm:
    scripts/build-guest-wasm.sh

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
    trap 'docker rm -f -v "$cid" >/dev/null 2>&1 || true' EXIT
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
    trap 'docker rm -f -v "$cid" >/dev/null 2>&1 || true' EXIT
    port="$(docker port "$cid" 5432/tcp | head -n1 | sed 's/.*://')"
    for _ in $(seq 1 180); do
        docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
        sleep 0.5
    done
    SYNK_TEST_REQUIRE_DB=1 \
    SYNK_TEST_DATABASE_URL="postgres://postgres:synk@127.0.0.1:${port}/postgres" \
        cargo test -p synk-link-tests --locked

# Held-route tests (task 10: upload for an offline receiver, download, expiry, quota,
# cancel, route switches, a tampering store) against the real server with file hold
# storage and a throwaway PostgreSQL container (needs Docker; fails rather than skips
# when Docker is not running). `just test-held 10` runs the suite ten times.
test-held runs="1":
    #!/usr/bin/env bash
    set -euo pipefail
    if ! docker info >/dev/null 2>&1; then
        echo "Docker is not running (start Docker Desktop: open -a Docker)." >&2
        exit 1
    fi
    cid="$(docker run -d --rm --label synk-held-test=1 -e POSTGRES_PASSWORD=synk -p 127.0.0.1::5432 postgres:17-alpine)"
    trap 'docker rm -f -v "$cid" >/dev/null 2>&1 || true' EXIT
    port="$(docker port "$cid" 5432/tcp | head -n1 | sed 's/.*://')"
    for _ in $(seq 1 180); do
        docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
        sleep 0.5
    done
    cargo test -p synk-link-tests --locked --test held --no-run
    for run in $(seq 1 {{runs}}); do
        echo "== held-route suite, run ${run} of {{runs}} =="
        SYNK_TEST_REQUIRE_DB=1 \
        SYNK_TEST_DATABASE_URL="postgres://postgres:synk@127.0.0.1:${port}/postgres" \
            cargo test -p synk-link-tests --locked --test held
    done

# Two engines through the generated Dart bindings in one `flutter test` process, against
# a real synk-server and PostgreSQL in Docker. Skips cleanly when Docker is not running.
# App <-> engine integration test (task 12, app/test_native).
test-app-engine:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! docker info >/dev/null 2>&1; then
        echo "SKIPPED test-app-engine: Docker is not running (start Docker Desktop: open -a Docker)."
        exit 0
    fi
    cargo build --locked -p synk-server -p synk_ffi
    case "$(uname -s)" in Darwin) lib=libsynk_ffi.dylib ;; *) lib=libsynk_ffi.so ;; esac
    lib="$PWD/target/debug/$lib"
    work="$(mktemp -d)"
    cid="$(docker run -d --rm --label synk-app-engine-test=1 -e POSTGRES_PASSWORD=synk -p 127.0.0.1::5432 postgres:17-alpine)"
    spid=""
    cleanup() {
        [ -n "$spid" ] && kill "$spid" >/dev/null 2>&1 || true
        docker rm -f -v "$cid" >/dev/null 2>&1 || true
        rm -rf "$work"
    }
    trap cleanup EXIT
    port="$(docker port "$cid" 5432/tcp | head -n1 | sed 's/.*://')"
    for _ in $(seq 1 180); do
        docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
        sleep 0.5
    done
    free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'; }
    api="$(free_port)"
    relay="$(free_port)"
    SYNK_DATABASE_URL="postgres://postgres:synk@127.0.0.1:${port}/postgres" \
    SYNK_LISTEN_ADDR="127.0.0.1:${api}" \
    SYNK_RELAY_HTTP_ADDR="127.0.0.1:${relay}" \
    SYNK_RELAY_PUBLIC_URL="http://127.0.0.1:${relay}" \
    SYNK_HOLD_STORAGE=fs SYNK_HOLD_FS_ROOT="$work/holds" \
    SYNK_RATE_REGISTER_CHALLENGE_PER_IP=100/min SYNK_RATE_REGISTER_PER_IP=100/min \
        target/debug/synk-server >"$work/server.log" 2>&1 &
    spid=$!
    for _ in $(seq 1 120); do
        curl -fsS "http://127.0.0.1:${api}/healthz" >/dev/null 2>&1 && break
        kill -0 "$spid" 2>/dev/null || { cat "$work/server.log" >&2; exit 1; }
        sleep 0.5
    done
    cd {{app}} && flutter test test_native \
        --dart-define=SYNK_FFI_LIB="$lib" \
        --dart-define=SYNK_TEST_SERVER="http://127.0.0.1:${api}" \
        --dart-define=SYNK_TEST_RELAY="http://127.0.0.1:${relay}" \
        || { echo "--- server log ---" >&2; tail -n 50 "$work/server.log" >&2; exit 1; }

# Real app UI + native engine against a local server, with synk-cli as the second
# device: onboarding, invites both ways, sends both ways, offline receiver (held),
# kill + resume, Transfers, Transfer details, You. Needs Docker; screenshots go to
# $SYNK_E2E_SHOTS (scripts/e2e/run.sh).
# End-to-end test of the macOS app (app/integration_test/e2e_test.dart).
e2e-macos:
    scripts/e2e/run.sh macos

# `just e2e-android emulator-5554`; default: the first emulator in `adb devices`.
# End-to-end test of the Android app on a running emulator (as e2e-macos).
e2e-android device="":
    scripts/e2e/run.sh android {{device}}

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

# Remove the harness topology, volumes, synk-net images, and its cargo cache mounts.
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

# The 0.2.1 "What's new" comes from CHANGELOG.md; sizes and SHA-256 values are FAKE
# (site/preview-manifest.json). View: python3 -m http.server -d site/_preview
# Render the download page (site/) with sample data into site/_preview (git-ignored).
site-preview:
    python3 site/build.py render --manifest site/preview-manifest.json --changelog CHANGELOG.md --out site/_preview
    @echo "Preview (fake sizes and checksums): $(pwd)/site/_preview/index.html"

# Install the commit-msg hook that enforces Conventional Commits (docs/RELEASING.md).
install-hooks:
    install -m 0755 scripts/git-hooks/commit-msg "$(git rev-parse --git-path hooks)/commit-msg"
    @echo "Installed commit-msg hook."
