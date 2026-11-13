# Synk app

Flutter UI for Synk (macOS arm64, Android). The Rust engine is linked through
`crates/synk-ffi` via flutter_rust_bridge; `rust_builder/` is cargokit build glue.
Use the `justfile` at the repo root (`just check`, `just codegen`, `just run-macos`).
