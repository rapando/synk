---
name: flutter-rust-bridge
description: How Synk's Flutter app talks to the Rust engine through crates/synk-ffi and flutter_rust_bridge - API shape, codegen, streams, threading, and per-platform build of the native library. Use when adding or changing any function, type, or event that crosses between Dart and Rust, or when a platform build of the Rust library fails.
---

# Dart ↔ Rust bridge

`crates/synk-ffi` is the only crate the app links. It is a thin, stable surface over `synk-core`.

## Before writing code

Check the flutter_rust_bridge version pinned in `Cargo.lock` / `pubspec.lock` and read that version's docs. Its codegen command, attributes, and stream types differ between major versions. Do not write annotations from memory.

## API shape

- **Coarse calls, not chatty ones.** One call starts a transfer; progress comes back as a stream. Never call across the bridge per chunk.
- **Plain data only.** Arguments and results are simple structs, enums, strings, integers, byte lengths. No iroh, tokio, or `synk-core` internal types in signatures; convert inside `synk-ffi`.
- **Files cross as paths or platform handles, never as bytes.** Dart must not read file contents into memory to hand to Rust. On Android, content URIs are resolved to a file descriptor on the platform side and the descriptor is passed down.
- **Events:** one `Stream<TransferEvent>` per engine instance, throttled in Rust (≤10 events/second per transfer). Dart filters by transfer id.
- **Errors:** every bridge function returns a typed error enum that Dart maps to a user-facing state. No panics across the boundary; catch at the edge.
- **Lifecycle:** `init(config)` once at app start, returns a handle. `shutdown()` flushes resume state. The engine must tolerate the UI isolate dying and reattaching (Android background, iOS suspension).

## Workflow for a change

1. Change `synk-core` and prove it with `synk-cli` and tests.
2. Add or adjust the wrapper in `synk-ffi`.
3. Run the project's codegen task (see `justfile` / `Makefile`; add one if missing) and commit generated Dart and Rust together with the change. Never hand-edit generated files.
4. Use it from Dart behind a repository class in `app/lib/engine/`; widgets do not import generated bindings directly.
5. Build and run on at least one mobile and one desktop target.

## Platform builds

| Target | Rust output | Notes |
|---|---|---|
| Android | `.so` per ABI (arm64-v8a, armeabi-v7a, x86_64) | Built via cargo-ndk; check the NDK version in the project config. |
| iOS | static lib / XCFramework (device arm64 + simulator) | Bitcode off. Link through the Xcode build phase. |
| macOS | arm64 dylib or static lib | Must be signed with the app; hardened runtime for notarisation. |

Keep the Rust toolchain pinned in `rust-toolchain.toml` with all required targets listed, so CI and laptops build the same thing.

## Common failures

- **Symbols missing at runtime on iOS release builds:** the linker stripped them; check the keep/force-load setting the pinned bridge version documents.
- **UI jank during transfers:** events not throttled, or a sync bridge call on the UI isolate. All calls that can block are async.
- **Generated code out of date:** CI runs codegen and fails if the working tree changes.
