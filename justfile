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
