# Synk: pending work

Status on 2026-11-14. Task numbers match `docs/PLAN.md`; behaviour is defined in `docs/SPEC.md` and `docs/PROTOCOL.md`.

Owner decision (2026-11-14): finish writing the code first and test later. Workers compile and run the fast existing test suites only. Long soak loops, manual demos, real-device runs and network-matrix runs move to the "Testing later" list below. Where a device is needed, use the Android emulator (AVDs `Pixel_8`, `Pixel_9`); there is no physical phone for now.

## Done (13 of 22, committed)

1 Scaffold · 2 Protocol and iroh spike · 3 Engine direct transfer · 4 Engine durable resume · 5 Compression and adaptive streams · 6 Server registry and login · 7 Server contacts and invites · 8 Server presence and relay · 9 Server hold store · 11 Network test harness · 13 App theme and components · 20 Vultr deployment config · 22 Engine server link

## In progress (uncommitted in the working tree, workers stopped)

### 10. Engine held route and encryption
Written so far: hold crypto module (`engine/hold_crypto.rs`), sender upload (`engine/hold_send.rs`), shared hold state (`engine/hold.rs`), link hold client (`link/hold.rs`), test file `crates/synk-link-tests/tests/held.rs`; download side (`engine/hold_recv.rs`) was in progress.
Left to write:
- Receiver download: fetch header, verify sender signature against the pinned device key, open HPKE, validate like a direct offer, ranged segment downloads, per-leaf AEAD open + leaf CV check, durable checkpoints, root check, rename, `delivered`.
- Route switching: receiver online mid-upload → direct; sender online mid-download → direct via `Resume`; back to hold when the peer disappears again. No leaf fetched twice.
- Expired / quota / cancel handling; `Engine::start` must not fail when the relay refuses or the server is down.
- CLI: `send @user` to an offline receiver goes through the hold; `recv` picks held files up; `transfers` shows Held/Expired.
- PROTOCOL.md §7 rationale for the security review.

### 12. FFI surface (Rust ↔ Flutter bridge)
Written so far: bridge API (`crates/synk-ffi/src/api/{synk,types}.rs`, `src/app/`), history store (`synk-core/src/history.rs`), Dart side (`app/lib/engine/*`: backend, store, fake engine, models, native engine, providers, repositories, UI mapping), generated bindings, tests under `app/test/engine/` and `app/test_native/`.
Left to write:
- Map the task 10 additions explicitly: `Route::Held`, `TransferState::Held { expires_at }`, `TransferState::Expired`, `TransferEvent::HoldProgress`, `ErrorCode::QuotaExceeded`, `HistoryOutcome::Expired`.
- Re-run codegen once task 10's types settle; `just codegen-check` must pass.
- Confirm `just check`, `flutter build macos --debug`, `just build-android`.

## Not started

| # | Task | Waits for | Notes |
|---|---|---|---|
| 14 | Device key and unlock | 12 | Native plugins: Android Keystore/StrongBox + BiometricPrompt; macOS Secure Enclave or Keychain + Touch ID fallback. Implement the Dart `DeviceSigner` and `SecretStore` callbacks task 12 defines. Biometric changes must NOT reset identity (`setInvalidatedByBiometricEnrollment(false)`). App lock on open and after 5 min in background. |
| 15 | App onboarding, chats, contacts | 13, 14 | Set up, Chats, Add a person (username + invite link + Waiting), invite confirmation from a deep link, You screen. Mockups: `docs/design/review-mockups.html`; rules: `synk-ui` skill. |
| 16 | App conversation and transfers | 15 | Conversation with all file states and notes, composer, mobile-data prompt over 100 MB, Transfer details sheet/panel, Transfers tab, macOS two-column layout with drag-and-drop. Desktop sidebar bottom rows: Transfers summary and You. |
| 17 | Platform background and entry points | 16 | Android foreground service + "Send with Synk" share target; macOS menu-bar lifetime and App Nap handling; save locations; deep-link registration (`synk://i/<token>`, later `https://<domain>/i/<token>`). |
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
- Task 12: `just test-app-engine` end to end through Dart; re-attach after isolate restart.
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
