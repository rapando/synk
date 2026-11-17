# Synk plan

Status: approved 2026-11-13. Update the Status column as tasks are accepted.

Every brief points the worker at `docs/SPEC.md`, the listed skills in `.claude/skills/<name>/SKILL.md`, and `filemap.md` (update it when adding or moving files). Tiers: fable / heavy / careful / medium / light.

| # | Task | Tier | After | Status |
|---|---|---|---|---|
| 1 | Scaffold workspace | medium | – | done |
| 2 | Protocol and iroh spike | heavy | 1 | done |
| 3 | Engine direct transfer | careful | 2 | done |
| 4 | Engine durable resume | fable | 3 | done |
| 5 | Engine compression and adaptive streams | careful | 4 | done |
| 6 | Server registry and login | medium | 2 | done |
| 7 | Server contacts and invites | medium | 6 | done |
| 8 | Server presence and relay | heavy | 6 | done |
| 9 | Server hold store | careful | 6 | done |
| 10 | Engine held route and encryption | fable | 4, 9, 22 | done |
| 11 | Network test harness | heavy | 4, 8 | done |
| 12 | FFI surface | careful | 4, 7, 22 | done |
| 13 | App theme and components | medium | 1 | done |
| 14 | Device key and unlock | careful | 12 | done |
| 15 | App onboarding, chats, contacts | medium | 13, 14 | done |
| 16 | App conversation and transfers | careful | 15 | done |
| 17 | Platform background and entry points | careful | 16 | done |
| 18 | Held-file wake-up | medium | 10, 17 | done |
| 19 | Tuning on bad networks | heavy | 5, 10, 11 | done |
| 20 | Vultr deployment | medium | 8, 9 | done |
| 21 | Security review | heavy | 18, 20 | done |
| 22 | Engine server link | careful | 4, 8 | done |
| 23 | Security fixes | careful | 21 | done |
| 24 | iOS port (local builds) | careful | 17 | Phases 0–3 done in code; untested on a device |
| 25 | Held-route tuning S1–S3 | careful | 10, 19 | written; tests not run; unmeasured |
| 26 | Time-left estimator | medium | 16 | written; tests not run |

## Briefs

**1. Scaffold workspace.** Create the cargo workspace (`synk-proto`, `synk-core`, `synk-ffi`, `synk-cli`), `server/` crate, and Flutter app in `app/` for macOS and Android, wired with flutter_rust_bridge so the app shows a string returned by `synk-core`. Pin toolchains, add a `justfile` with build/test/lint/codegen/run commands, format and lint config, and a CI workflow. Record versions in SPEC §11 and commands in `CLAUDE.md`. Requires Flutter and the Android SDK on the machine. *Verify:* `just check` passes; the macOS app launches and shows the string; an Android debug APK builds.

**2. Protocol and iroh spike.** Read the current iroh and iroh-blobs documentation and source for the pinned version. Decide what Synk uses as-is (endpoint, relay, verified streaming) versus builds itself (resume state, compression, held route). Write `docs/PROTOCOL.md` (messages, versioning, chunk scheme, resume handshake, route upgrade, held-file encryption scheme using reviewed crates) and define the wire types in `synk-proto`. Prove with a throwaway two-endpoint transfer in `synk-cli`. Also determine whether a hardware-held key can be the network identity or must certify a transport key. Skills: transfer-engine, device-identity. *Verify:* doc reviewed by the orchestrator; proto crate compiles with round-trip serialisation tests; spike transfers a file between two local endpoints.

**3. Engine direct transfer.** Implement connections behind `synk-core::net`, chunked streaming send/receive with BLAKE3 verification, `.synkpart` handling, the `TransferEvent` stream, cancel, and multi-file sends with an optional note. `synk-cli send/receive` between two processes. Skill: transfer-engine. *Verify:* integration tests for edge sizes (0 B, 1 B, chunk ± 1, multi-GB sparse) end byte-identical; memory stays flat on a 5 GB file.

**4. Engine durable resume.** Persist resume state atomically on both sides; resume handshake; automatic reconnect; recovery from kill at any point including mid-state-write; corrupted partial chunk detection. Skill: transfer-engine, network-testing (fault cases 1–5, 8). *Verify:* fault-injection and property tests pass; bytes re-sent after an interruption never exceed the interrupted chunks.

**5. Engine compression and adaptive streams.** Per-file zstd decision by sampling; parallel QUIC streams; one policy module that adapts stream count and chunk size from measured loss and RTT, unit-tested on synthetic inputs; small-file batching. Skill: transfer-engine. *Verify:* tests pass; compressible payload shrinks, incompressible payload is not compressed; no invariant regressions in task 4's suite.

**6. Server registry and login.** axum service, PostgreSQL migrations, username registration with normalisation from `synk-proto`, challenge–response login, sessions, rate limits, 90-day release job, `.env.example`. Skills: synk-server, device-identity. *Verify:* integration tests incl. duplicate-username race and replayed nonce; `synk-cli register/login` works.

**7. Server contacts and invites.** Add-edges, mutual-connection rule, invite tokens (hashed at rest, single use, expiry, cancel), accept endpoint that connects both sides atomically, contact list with pinned keys. Skill: synk-server. *Verify:* tests for one-sided add (not connected), mutual add, invite reuse, expired and cancelled invite, concurrent accept.

**8. Server presence and relay.** Presence and address brokering restricted to connected contacts; iroh relay integrated or run alongside, authenticated to registered devices. Skill: synk-server. *Verify:* two `synk-cli` clients on networks that cannot connect directly transfer through the relay; a non-contact cannot learn presence.

**9. Server hold store.** Resumable chunk upload/download to S3-compatible storage, quotas from config (5 GB / 20 GB), 24 h expiry via sweeper and read-time check, delete on confirmed delivery, idle-upload cleanup. Skill: synk-server. *Verify:* injectable-clock tests for expiry, quota, resume of a half upload, double delivery confirmation; nothing served after expiry.

**10. Engine held route and encryption.** Encrypt-for-receiver per PROTOCOL.md, upload when the receiver is offline, switch to direct if they appear, receiver download with the same verification and resume, expiry surfaced as Expired. Route upgrade/downgrade mid-transfer across all four routes. Skills: transfer-engine, device-identity. *Verify:* fault cases 6–7; server-side bytes are ciphertext; end-to-end test with receiver offline then online.

**11. Network test harness.** `tests/net/profiles.toml`, a scripted shaped-link environment that runs in CI (network namespaces/containers with netem) plus a documented macOS-local option, payload generators, and a results table reporter. Skill: network-testing. *Verify:* one command runs all profiles against `synk-cli` and prints medians of three runs.

**12. FFI surface.** `synk-ffi` API per the flutter-rust-bridge skill: init/shutdown, register/login, contacts/invites, send, pause/resume/cancel, transfer details, one event stream; Dart repository classes in `app/lib/engine/`; codegen in CI. *Verify:* Dart integration test sends a file between two engine instances; CI fails on stale generated code.

**13. App theme and components.** Tokens in `app/lib/theme/`, fonts, and shared components (row, avatar, file bubble in all states, progress bar, pill, sheet, buttons, tab scaffold with phone and desktop layouts). Skill: synk-ui. *Verify:* golden tests for each component state; a gallery screen for orchestrator visual review.

**14. Device key and unlock.** Native plugins: Android Keystore/StrongBox + BiometricPrompt; macOS Secure Enclave or documented Keychain fallback + LocalAuthentication; signing interface used by login; app lock. Skills: device-identity, platform-release. *Verify:* on the real Mac and a real Android phone, key creation, sign, relaunch, and invalidated-key path work; findings recorded in SPEC §11.

**15. App onboarding, chats, contacts.** Set up, Chats, Add a person (username, invite link create/share/cancel, Waiting), invite confirmation via deep link, You (code, saved devices, settings). Skill: synk-ui. *Verify:* golden tests per state; two devices connect by link and by mutual add against a local server.

**16. App conversation and transfers.** Conversation with all file states and notes, composer with file picking, mobile-data prompt over 100 MB, Transfer details sheet/panel, Transfers tab, local history in SQLite, macOS two-column layout and drag-and-drop. Skill: synk-ui. *Verify:* golden tests; Mac ↔ Android transfer through the UI incl. pause, cancel, and connection loss.

**17. Platform background and entry points.** Android foreground service and share target; macOS menu-bar lifetime and App Nap handling; save locations and permissions; deep-link registration. Skill: platform-release. *Verify:* transfer continues with the Android app backgrounded and the Mac window closed; killed app resumes on relaunch.

**18. Held-file wake-up.** Push token registration and FCM data message on Android (or the chosen alternative), background fetch of held files; macOS fetch on reconnect. Skills: platform-release, synk-server. *Verify:* file sent to a closed Android app arrives without opening it.

**19. Tuning on bad networks.** Run the harness, set throughput targets per profile with the orchestrator, tune the adaptive policy and congestion settings, report before/after. Skill: network-testing. *Verify:* results table for all profiles, three runs each, no corruption, no regression on any profile.

**20. Vultr deployment.** `deploy/` with container definitions, TLS reverse proxy, database, backups, firewall rules, and a runbook. Does not deploy; the owner runs it or asks for it explicitly. *Verify:* stack comes up locally with one command; runbook reviewed.

**21. Security review.** Review the whole system against the device-identity skill's checklist and the `security-reviewer` agent's list; produce findings with severity. Fixes are planned as follow-up tasks. *Verify:* written report; no unexamined area.

**22. Engine server link.** (Added during the build: the engine needs a client for the Synk server before the held route and the app bridge can exist.) In `synk-core`: HTTP client for the server API and the `/v1/events` WebSocket; registration, login and certificate rotation through `DeviceSigner`; one key store for device/transport/hold keys (replacing the two CLI key formats); contacts and invites calls; a server-backed `AddressBook` and `ContactPolicy` kept current from the presence snapshot and events; presence publishing after every relay connect and address change; relay configuration from the server URL. *Verify:* two `synk-cli` processes that know only a server URL and each other's username connect by invite, find each other through the server, and transfer directly and through the relay; integration tests against a real server.

**24. iOS port (local builds).** (Added after the build; SPEC §2 allows local builds to the owner's iPhone with a free Apple ID.) Engine and bridge build for `aarch64-apple-ios` (libc pin, PROTOCOL R18); Secure Enclave key and unlock; document picker with bookmarks (PROTOCOL R4); `synk://` links; `make ios` / `make ios-run`. No push, no https invite links, no share-sheet extension (`app/README.md` "iOS limits"). Skills: platform-release, device-identity, flutter-rust-bridge. *Verify:* install on a real iPhone; key creation, unlock, send and receive with the Mac and Android, resume after a kill. Not done yet.

**25. Held-route tuning S1–S3.** (Added after the build.) S1: upload prefetch pipeline (`hold_send::upload_segments`); S2: adaptive upload and download windows (`hold::Window`, PROTOCOL §7.3 "Engine behaviour"); S3: the server streams hold bodies into storage (PROTOCOL §7.3 "Bodies"; no wire change). Skills: transfer-engine, synk-server, network-testing. *Verify:* `just check`; network-testing profiles for the held route before and after. Neither has been run; no speed claim until then.

**26. Time-left estimator.** (Added after the build.) `synk-ffi` `app/model.rs`: time left hidden for the first seconds of a moving stretch, then the smoothed recent speed blended with the average since start or the last route change; stage durations in Transfer details. Skill: synk-ui. *Verify:* model unit tests (`crates/synk-ffi/src/app/model/tests.rs`) and widget tests; not run yet.
