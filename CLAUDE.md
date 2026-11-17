# Synk

Rust engine (iroh/QUIC) + Rust server + Flutter app (macOS arm64, Android). Peer-to-peer file sharing in a chat-style UI.

- Spec: `docs/SPEC.md` · Plan and task status: `docs/PLAN.md` · Where things live: `filemap.md`
- Area rules: `.claude/skills/<name>/SKILL.md` (transfer-engine, synk-server, synk-ui, flutter-rust-bridge, device-identity, network-testing, platform-release)

## Commands

`just check` (fmt-check + lint + test; run before reporting) · `just fmt` · `just lint` (clippy `-D warnings`, flutter analyze) · `just test` · `just codegen` / `just codegen-check` (bridge bindings; commit them) · `just cli <args>` · `just run-macos` (needs Xcode + CocoaPods) · `make mac` / `make mac-run` / `make doctor` (local release builds with the live-server defines; `make` delegates codegen and check to `just`) · `just build-android` (debug APK; first run installs the NDK)

## Conventions

- Wire types live only in `crates/synk-proto`. Never redefine them in the server, FFI, or Dart.
- Protocol, keys, and server API: `docs/PROTOCOL.md`; keep it and `synk-proto` in step.
- iroh is imported only inside `synk-core::net` (exception: the server's relay module imports `iroh-relay`). Check the pinned version's docs before using its API; same for flutter_rust_bridge.
- A received file must be byte-identical. Transfers resume from the last verified chunk after network loss, kill, or reboot. Never weaken this for speed.
- The server never sees plaintext or private keys. Keys, tokens, and signatures never appear in logs.
- The UI holds no transfer logic and uses only theme tokens and the wording in the synk-ui skill (Direct, Relayed, Held, Paused, Delivered, Saved, Expired).
- `designs/` is Stitch reference only; SPEC §7 and the synk-ui skill override it.
- Speed or resume claims need numbers from the network-testing profiles.
- Commit messages follow Conventional Commits (`feat:`, `fix:`, `feat!:` …); they drive the semver version and changelog via release-please (`docs/RELEASING.md`).
- Update `filemap.md` when adding or moving files. Never push, deploy, or upload builds unless asked.
