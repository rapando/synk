# Synk: pending work

Status on 2026-11-14. Task numbers match `docs/PLAN.md`; behaviour is defined in `docs/SPEC.md` and `docs/PROTOCOL.md`.

Owner decision (2026-11-14): finish writing the code first and test later. Workers compile and run the fast existing test suites only. Long soak loops, manual demos, real-device runs and network-matrix runs move to the "Testing later" list below. Where a device is needed, use the Android emulator (AVDs `Pixel_8`, `Pixel_9`); there is no physical phone for now.

## Done (18 of 22; 16 not yet committed)

1 Scaffold · 2 Protocol and iroh spike · 3 Engine direct transfer · 4 Engine durable resume · 5 Compression and adaptive streams · 6 Server registry and login · 7 Server contacts and invites · 8 Server presence and relay · 9 Server hold store · 10 Engine held route and encryption (code complete; testing deferred) · 12 FFI surface (code complete; testing deferred) · 14 Device key and unlock (code complete; testing deferred) · 15 App onboarding, chats, contacts (code complete; testing deferred) · 16 App conversation and transfers (code complete; testing deferred) · 11 Network test harness · 13 App theme and components · 20 Vultr deployment config · 22 Engine server link · 15 App onboarding, chats, contacts (code complete; testing deferred)

## In progress

### 10. Engine held route and encryption — DONE (code complete 2026-11-14, committed)
 Written: hold crypto (`engine/hold_crypto.rs`: HPKE header, per-leaf AEAD, envelope signature, content-key wrap at rest, RFC 9180 A.2.1 vectors + negative tests), shared hold state and manager/janitor (`engine/hold.rs`: `HoldService`, `HeldTuning`, ready-hold inspection against the pinned device key, replay list, durable delete list), sender upload (`engine/hold_send.rs`, driven from `engine/send.rs`: upload at once when presence says offline, after 30 s otherwise; resume from the server's status; `Held{expires_at}`; `HoldDelivered` → Delivered; `HoldExpired`/410 → Expired; quota → `Failed(QuotaExceeded)` + `Cancel`; holds deleted on cancel, on direct delivery, at the end), receiver download (`engine/hold_recv.rs`, driven from `engine/receive.rs`: same schedule/reservation/verification/checkpoint/finisher as lanes, ranged GETs at sealed-leaf boundaries, `POST delivered` retried, `Delivered` answer for a re-offered ended send), route switching both ways (`Via::Session` preferred over `Via::Hold`; `Resume` carries leaves from either route), link wiring (`link/hold.rs`, `EngineControl::{hold_event, link_connected, peer_presence}`), `Engine::start` tolerant of a refused or absent relay (`EngineConfig::relay_wait`), store additions (`HoldUpload`, `h<i>.sealed`, `holds/deletes.cbor`, `holds/ended.log`), CLI (`send --wait`, Held/Expired in `transfers`, `recv` fetches held files), PROTOCOL §4.4/§6/§7 incl. the §7.1 rationale for the security review, `just test-held`.
Tests written: `engine/hold_tests.rs` (in-memory hold store: round trip, kills both sides, outage, route switches, expiry, quota, cancel, tampering, replay, deferred offer, grace time, relay-less start) and `crates/synk-link-tests/tests/held.rs` (real server + PostgreSQL: the same cases end to end, ciphertext-only storage scan, storage empty afterwards, tampering storage, removed contact, partly delivered multi-file send).
Left: see "Testing later"; the security review (task 21) of §7.1 and `hold_crypto.rs`; task 12 maps the new types.

### 12. FFI surface (Rust ↔ Flutter bridge) — DONE (code complete 2026-11-14, committed)
Written: bridge API (`crates/synk-ffi/src/api/{synk,types}.rs`, `src/app/`), history store (`synk-core/src/history.rs`), Dart side (`app/lib/engine/*`), generated bindings, tests under `crates/synk-ffi`, `app/test/engine/`, `app/test_native/`. Task 10 mapped case by case (no catch-all arms): `Route::Held` → `RouteKind::Held`; `Held{expires_at}` → `Phase::Held` + `held_hours_left` (re-sent when the whole hours change, checked each minute) + details `held_expires_at`; `Expired` / `HistoryOutcome::Expired` → `Phase::Expired` (outgoing: `can_send_again` → `send_again`); `HoldProgress` / `Compression` → Transfer details; `QuotaExceeded` → Failed `quota_exceeded` with `error_message` naming the 5 GB / 20 GB limits; relay refusal → `LinkStatus.relay = Refused` + `relay_detail`. Fake engine simulates Held, Expired, hold progress, compression, quota, relay refusal. macOS podspec links SystemConfiguration (iroh netwatch). Checks run: fmt, clippy, `cargo test -p synk_ffi`, `synk-core --lib`, `just codegen-check`, `dart format`, `flutter analyze`, `flutter test`, `flutter build macos --debug`.
Left (testing, deferred): `just test-app-engine` end to end, `just build-android`, full `just check`.

### 14. Device key and unlock — DONE (code complete 2026-11-14, not committed)
Written: plugin `app/packages/synk_platform_keys` (Android Kotlin: Keystore P-256 device key in StrongBox or TEE, 10 s time-bound auth so one BiometricPrompt covers both registration signatures, `setInvalidatedByBiometricEnrollment(false)`, `KeyPermanentlyInvalidatedException` → invalidated, AES-256-GCM wrapping key without user auth; macOS Swift: Secure Enclave key via CryptoKit with `.userPresence`, one `LAContext` per sign, Keychain fallback, AES-GCM wrapping key in the login Keychain for ad-hoc builds), Dart `ChannelPlatformKeys` (`lib/engine/platform_keys.dart`), `PlatformKeys.deleteDeviceKey` called by `NativeEngine.wipeIdentity`, app lock (`lib/lock/`), engine start in `main.dart` (`lib/engine/engine_start.dart`), `MainActivity` → `FlutterFragmentActivity`, SPEC §11 record (macOS: Secure Enclave). Checks: dart format, flutter analyze, flutter test, `flutter build macos --debug`, debug APK via `flutter build apk --debug --target-platform android-arm64` (the full three-ABI `just build-android` compiled the plugin and app Kotlin but ran out of disk while packaging `synk_ffi`; the Rust Android build cache, about 20 GB, was deleted afterwards).
Test later: on the Mac, registration (one Touch ID/password prompt for both signatures), app lock on open and after 5 min, wrap/unwrap after a rebuild (login-Keychain prompt), Secure Enclave path in the log; on the emulator and a real phone, StrongBox vs TEE, BiometricPrompt with fingerprint and PIN, adding a fingerprint keeps the identity, removing the screen lock → invalidated → re-registration, reset → new device key, Android 9–10 weak-biometric path.

## Not started

| # | Task | Waits for | Notes |
|---|---|---|---|
| 14 | Device key and unlock | 12 | **DONE (code complete 2026-11-14; see above).** Test later: real-device StrongBox and BiometricPrompt (fingerprint + PIN, one prompt per registration), Secure Enclave on the Mac, the invalidation path (remove screen lock → re-register), reset → new key. |
| 15 | App onboarding, chats, contacts | 13, 14 | **DONE (code complete 2026-11-14, not committed).** Splash/start failure, Set up, Chats, Add a person, Invite confirmation (`openInvite`), You, desktop sidebar rows; widget + golden tests with `FakeEngine`. Test later on the Mac and emulator: real registration from Set up (Touch ID / fingerprint label from the new `deviceInfo` plugin method, no-screen-lock path), invite share sheet on Android, copy fallback on macOS, QR scan of Show code, reset → Set up, invite error texts against the real server (they are matched on the server's answer text). TODO: "Use mobile data" is stored only (needs the network type, task 17); "Compress when it helps" is stored only (the bridge has no compression switch). |
| 16 | App conversation and transfers | 15 | **DONE (code complete 2026-11-14, not committed).** Conversation (all file states incl. Cancelled and Waiting for Wi-Fi, notes under the last file, day separators, long-press/secondary-click menu), composer tray (file_selector picker, note ≤ 500 with counter), mobile-data question over 100 MB with a persisted "Wait for Wi-Fi" queue, Transfer details sheet / 340 px desktop panel, Transfers tab, macOS drag-and-drop (desktop_drop) and ⌘O, empty pane, You pane ≤ 560 px, disabled buttons; widget + golden tests with `FakeEngine`. Test later on the Mac and emulator: pick and send real files (NSOpenPanel in the sandbox, Android SAF picker), drop from Finder into the tray and send, Open / Show in folder on macOS, Share on Android, Pause/Resume/Cancel/Send again/Delete against the real engine, details telemetry live, the Wait-for-Wi-Fi queue once task 17 sets the metered flag. TODOs (task 17): Android Open needs a FileProvider for Downloads/Synk (only Share is offered now); the route line has no network type ("Direct · Wi-Fi" shows "Direct"); dropped and picked macOS files are readable only for this run (persist security-scoped bookmarks so a send resumes after a restart); Android's picker copies each file into the app cache (large files take twice the space and resume breaks if the cache is cleared; consider an `ACTION_OPEN_DOCUMENT` path with persisted URI permission); Checksum row omitted (the bridge exposes no root hash). |
| 17 | Platform background and entry points | 16 | Android foreground service + "Send with Synk" share target; macOS menu-bar lifetime and App Nap handling; save locations; deep-link registration (`synk://i/<token>`, later `https://<domain>/i/<token>`). From task 16: call `EngineLifecycle.setMetered` from the platform's connectivity (drives `meteredProvider`, the 100 MB question and the Wait-for-Wi-Fi queue); network type for "Direct · Wi-Fi"; Android Open (FileProvider); persisted macOS file access; share-target files go into `draftProvider(username)`. |
| 18 | Held-file wake-up | 10, 17 | FCM data message on Android (owner creates a free Firebase project); macOS fetches over its own connection while in the menu bar. |
| 19 | Tuning on bad networks | 5, 10, 11 | Use `tests/net` harness. Fix the problems in "Known problems" below; then set per-profile targets. |
| 21 | Security review | 18, 20 | `security-reviewer` agent over the whole system, including the held-file encryption construction. Fixes become follow-up tasks. |

## Known problems to fix (from the task 11 baseline, measured before task 5)

- Network switch (address change) stalls direct transfers for a minute or more; 2 of 3 runs failed in one case. Suspected: reconnect treated as a duplicate connection (`engine/session.rs`, PROTOCOL §4.1 case b).
- Losing the direct path stalls about 15 s before the relay takes over.
- Lossy Wi-Fi (8% bursty loss): direct 5–10% of link capacity; relayed runs often did not finish within 90 s.
- 4G: 11–14% of link capacity.
- A configured relay adds about 3 s before the first byte.
- Full disk: up to 8 MiB re-downloaded on every retry while the disk stays full.
- A send killed while still hashing is not resumed; the app must re-issue it.
- A receiver waits indefinitely for the final acknowledgement if the sender never returns.
- Engine keep-alive every 2 s may cost battery when idle (check in task 17).

## Testing later (deferred by owner decision)

- Task 10: held-route integration suite ×10, manual 200 MB demo with kills on both sides, server storage empty afterwards, ciphertext scan of storage.
- Task 12: `just test-app-engine` end to end through Dart; re-attach after isolate restart; `just build-android`.
- Tasks 14–18: run on the Android emulator (`Pixel_8`/`Pixel_9`) and the Mac; later on a real phone (StrongBox, BiometricPrompt, background limits, FCM).
- Task 19: full `tests/net` matrix and fault cases on the current engine, three runs each; record before/after.
- Re-run the 1 GiB / 3 GiB large-file tests (`just test-large`).
- Deployment: real DNS, Let's Encrypt, Vultr region and object storage, QUIC address discovery from outside.

## Needed from the owner

- A domain (until then only `synk://` invite links work).
- A free Firebase project when task 18 starts.
- A physical Android phone for final testing.
- Vultr checks before deploying (`deploy/RUNBOOK.md` §17): region, object storage availability, egress pricing.
- More free disk space helps; builds regularly fill the remaining ~12 GB.
