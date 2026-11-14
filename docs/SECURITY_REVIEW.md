# Synk security review (task 21)

Date: 2026-11-14. Branch `dev`. A read-only review of the whole system against `.claude/skills/device-identity/SKILL.md`, the `security-reviewer` checklist, SPEC §5–§6, and PROTOCOL §3, §4, §7, §8. No source file was changed.

**Counts: critical 0 · high 0 · medium 2 · low 7 · info 10.**

CONFIRMED means the code path was traced (or reproduced). SUSPECTED means it depends on runtime or platform behaviour that was not run. Two helper reviews (server, platform) were started but their reports did not arrive in time. The lead reviewer examined those areas directly, and everything below was checked by the lead reviewer.

## Medium

### M1 — the sender shows Delivered on the server's word alone (CONFIRMED)
- **Component:** engine, held route (sender).
- **Where:** `crates/synk-core/src/engine/send.rs:1210-1213` (hold status `delivered` → `HoldOutcome::Delivered`), `send.rs:1259-1263` (`on_hold_ended` → `on_delivered`), `crates/synk-core/src/engine/hold.rs:480-481` (`ServerEvent::HoldDelivered` → broadcast).
- **Scenario:** a compromised or buggy server answers `GET /v1/holds/{id}` with `state: delivered`, or pushes `HoldDelivered{hold_id}`, for a hold the receiver never downloaded. The sender then:
  - marks the file Delivered;
  - forgets the send;
  - queues the hold for deletion.

  The receiver never gets the file, and the sender has nothing left to resend from.
- **Why it matters:** PROTOCOL §7.1 treats the server as untrusted ("may read, drop, replace … mis-attribute"). SPEC §7 "Delivered" means the receiver verified and saved the file. Withholding is an accepted risk; a false Delivered is a false integrity claim.
- **Fix:**
  - The receiver signs a delivery receipt with its transport key: a new domain tag, e.g. `"synk/hold/v1/delivered\0" || hold_id || transfer_id || file_index u32 || root`.
  - The receiver sends it with `POST /v1/holds/{id}/delivered`. The server stores it and relays it in `HoldDelivered` and in the status.
  - The sender marks the file Delivered only after verifying the receipt under the receiver's pinned certificate.
  - Without a valid receipt the send stays Held (or is shown as unconfirmed) and keeps its state for a direct `Delivered`.
- **Status: Fixed (2026-11-14, code complete).** The receiver signs a delivery receipt with its certified transport key: `HoldReceipt{version, cert, signature}` over `"synk/hold/v1/receipt\0" || hold_id || transfer_id || file_index u32 || root` (`synk_proto::hold::receipt_signing_bytes`; `engine/hold_crypto.rs::sign_receipt`) and sends it in `POST /v1/holds/{id}/delivered` (`HoldDeliveredRequest`, now required: 400 without one). The server stores it opaque on the tombstone (migration `0006_hold_receipts.sql`) and returns it in the status, the sender's list, and `HoldDelivered{hold_id, receipt}`. The sender marks the file Delivered only if `synk_proto::verify::verify_hold_receipt` accepts it (certificate under the pinned device key, generation not below the newest known, signature for this hold, transfer, file, and root). Otherwise the file is recorded `unconfirmed` (never held again, so a lying server cannot make it loop), the send is kept and shown `Paused(Offline)`, and it completes only on the receiver's own `Delivered` (or a direct pull). PROTOCOL §4.4 and §7.3 updated. Tests: `synk_proto::hold::tests::receipt_bytes_have_a_fixed_layout_and_bind_every_field`, `receipt_round_trips_through_cbor_within_its_bound`, `synk_proto::verify::tests::hold_receipt_verifies_only_for_its_hold_file_and_receiver`, `engine::hold_crypto::tests::receipts_are_signed_by_the_receiver_and_verify_only_for_their_file`, `engine::hold_tests::delivery_without_the_receivers_receipt_is_not_believed` (forged receipt in the event, none in the status, a restart, then direct delivery), the existing held-route tests (now delivered through real receipts), and server `api::holds::happy_path_out_of_order_with_repeat_then_ranged_download_and_delivery` and `ready_and_delivered_events_reach_only_the_right_device` (Docker; not run here) (missing, empty, oversized receipt → 400; receipt in status, list, and event; a repeat keeps the first).

### M2 — the macOS Keychain fallback device key is a raw software key with no Keychain-enforced unlock (CONFIRMED in code; applies only when the Secure Enclave is not used)
- **Component:** `synk_platform_keys` (macOS).
- **Where:** `app/packages/synk_platform_keys/macos/Classes/SynkPlatformKeysPlugin.swift:193-196` creates `P256.Signing.PrivateKey()` and stores its `rawRepresentation`. `:163` and `:427-436` write it as a generic-password item with no `kSecAttrAccessControl`. `:134-139` and `:236-237` load it and sign in process. The only gate is the app's own `LAContext` evaluation before `signAll`.
- **Scenario:** on a Mac where the Secure Enclave is unavailable or refuses the key (Intel without T2, VMs, or the `catch` at `:185`), the fallback runs. Any code that can read that Keychain item can copy the device private key and impersonate the identity for good, with no unlock prompt:
  - code injected into or running as Synk;
  - with the login Keychain (ad-hoc builds), any process whose access the user approves once.

  The impersonation includes rotating to its own transport key. There is no recovery.
- **Why it matters:** the device-identity skill says "Keychain key gated by Touch ID or password" and "private keys never leave secure hardware". Here the gate is enforced by app code, not by the Keychain, and the key is exportable.
- **Fix:**
  - Store the fallback key with `kSecAttrAccessControl` = `SecAccessControlCreateWithFlags(…, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .userPresence)`.
  - Read it with `kSecUseAuthenticationContext` set to the evaluated `LAContext`, so the Keychain itself demands the unlock. Better still, store it as a Keychain `SecKey` (`kSecClassKey`) with that access control and sign through `SecKeyCreateSignature`.
  - Log which path is in use (already done) and record it in SPEC §11.

- **Status: Fixed (2026-11-14, code complete; not yet run in the app).** The fallback is now a P-256 `SecKey` generated inside the Keychain (`SecKeyCreateRandomKey`, `kSecAttrIsPermanent`, `kSecAttrIsExtractable = false`) and used through `SecKeyCreateSignature` with the evaluated `LAContext`; no raw key bytes exist in the process or the Keychain. Entitled builds put it in the data-protection Keychain with `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `.userPresence` (Keychain-enforced unlock). Ad-hoc builds get errSecMissingEntitlement there and the file-based Keychain has no `SecAccessControl` (TN3137), so the key is in the login Keychain, non-extractable (an ad-hoc probe confirmed `SecKeyCopyExternalRepresentation` and `SecItemExport` both refuse, -25316), usable without a prompt only by the creating app's code signature (default ACL); user presence there is still the app's LocalAuthentication prompt. Residual risk (ad-hoc fallback only): code running as Synk, or a process the user approves in a Keychain prompt, can sign with the key while it runs but cannot copy it. An old raw fallback record reads as invalidated (re-register). SPEC §11 records this.

## Low

### L1 — a received name can still start with a dot (CONFIRMED, reproduced)
- **Where:** `crates/synk-core/src/names.rs:72-76` (`sanitize`).
- **Scenario:** whitespace between dots survives `trim_start_matches('.')` and is trimmed afterwards. Results: `". .bashrc"` → `".bashrc"`, `". . .ssh"` → `". .ssh"`. The peer gets a hidden file in the save folder.
- **Why it matters:** PROTOCOL §4.4 and the skill promise "leading dots (no hidden files)".
- **Fix:** trim dots and whitespace together, e.g. `trim_start_matches(|c: char| c == '.' || c.is_whitespace())`, then test those inputs.
- **Status: Fixed (2026-11-14, code complete).** `sanitize` trims dots and whitespace together at both ends. Test: `names::tests::whitespace_between_leading_dots_leaves_no_hidden_name` (`". .bashrc"`, `". . .ssh"`, Unicode spaces, all-dots names).

### L2 — the `Hello` rollback floor ignores the generation the directory already accepted (CONFIRMED)
- **Where:**
  - `crates/synk-core/src/engine/session.rs:395-405`: the floor is only the `peers/` generation learned from earlier `Hello`s.
  - `crates/synk-core/src/link/directory.rs:415-428`: `pinned_device` also admits a transport key that live presence reports for a contact.
- **Scenario:**
  1. B's generation-N transport secret is stolen, and B rotates to N+1.
  2. A learns N+1 through `ContactCertRotated` (stored in `contacts.cbor`) but has had no `Hello` with B since.
  3. The attacker uses the old key, and a lying server or presence entry reports that key for B.
  4. The attacker passes the hook, and `check_peer_cert` accepts generation N.
- **Fix:**
  - Use the larger of the `peers/` generation and the directory's pinned certificate generation as the floor (e.g. `ContactPolicy::highest_generation`).
  - Accept a presence-reported key only when no newer certified key is pinned.
- **Status: Fixed (2026-11-14, code complete).** `Hello` uses the larger of the `peers/` generation and `ContactPolicy::highest_generation` (the pinned certificate's generation in `ServerDirectory`) as the floor. The directory remembers the last 8 transport keys a newer certificate replaced (`StoredContact::retired`, serde default) and presence never vouches for them. Tests: `engine::tests::hello_floor_includes_the_directorys_newer_generation`, `link::directory::tests::presence_never_vouches_for_a_replaced_transport_key`.

### L3 — a misbehaving contact can grow the peer's memory without bound (CONFIRMED)
- **Where:**
  - `crates/synk-core/src/engine/session.rs:439`: an unbounded per-session queue.
  - `session.rs:526-546` and `:599-623`: a reply is queued per incoming `Resume`, `Cancel`, or malformed frame.
- **Scenario:** a connected contact streams small control messages and never reads its control stream. `write_loop` stops at QUIC flow control while `read_loop` keeps queueing replies, until the app runs out of memory.
- **Fix:** use a bounded channel per session and close the session when it is full, or stop reading while the outgoing queue is above a limit.
- **Status: Fixed (2026-11-14, code complete).** The per-session control queue is bounded (`session::CONTROL_QUEUE_CAP` = 16,384 messages); on overflow the session closes with code 0, reason "control queue full", and both sides reconnect. Test: `engine::tests::control_flood_from_a_peer_that_never_reads_closes_the_session` (a raw peer with a 4 KiB receive window floods `Cancel`s and never reads).

### L4 — release builds accept an `http://` server URL (CONFIRMED)
- **Where:** `crates/synk-core/src/link/client.rs:247-253`. The URL comes from `--dart-define=SYNK_SERVER_URL` (`app/lib/engine/engine_start.dart:16`).
- **Scenario:** a release build made with an `http://` URL sends session, invite, and push tokens in cleartext. reqwest ignores Android's cleartext policy.
- **Fix:** refuse `http://` unless the build is a debug build or the host is loopback.
- **Status: Fixed (2026-11-14, code complete).** `link::client::check_url`: `https://` always; `http://` in every build only for loopback (`localhost`, `127/8`, `::1`); debug builds also for private-network IP literals (`10/8` incl. the emulator's `10.0.2.2`, `172.16/12`, `192.168/16`, `169.254/16`, `fc00::/7`, `fe80::/10`) and single-label Docker host names. Enforced by `ServerClient::new`, by `ServerLink::open` (server and relay URLs), and by the FFI `init` for the server and relay URLs (`InvalidArgument`). Operator tools opt out explicitly: `LinkConfig::allow_plain_http` (default `false`, never set by the app or FFI) is set only by `synk-cli --allow-plain-http`, which the network harness (release-built CLI, lab server on `10.77.3.10`) and the local smoke test (plain relay listener in Docker) pass; without it a release-built CLI refuses them too. Card mode (no API server) does not check `--relay`. Tests: `link::client::tests::plain_http_is_refused_outside_loopback_in_release_builds` (both build kinds), `link::client::tests::plain_http_anywhere_only_with_the_opt_in`, `link::tests::open_refuses_plain_http_urls_unless_allowed`, `app::tests::plain_http_urls_outside_loopback_are_refused_before_start` (synk-ffi), and synk-cli's `allow_plain_http_is_an_explicit_server_mode_switch`.

### L5 — sessions survive a key rotation (CONFIRMED; documented behaviour)
- **Where:** `server/src/routes/certs.rs:44-80` and `db::devices::rotate`. Only relay connections are closed (PROTOCOL §8.2 "Relay access"). PROTOCOL §3.3 says "Existing sessions stay valid across a rotation".
- **Scenario:** an attacker who stole the key store (transport and hold secrets) logs in and keeps a 12 h session. After the victim rotates (the only remedy for a compromise), that session can still:
  - list and download the victim's holds (and open them with the stolen hold secret until the senders re-seal);
  - cancel or delete holds;
  - read contacts and presence addresses;
  - keep an event stream.
- **Fix:** on `POST /v1/certs`, delete every other session of the device and close their event connections, keeping only the calling session.
- **Status: Fixed (2026-11-14, code complete).** Server: `db::devices::rotate` deletes every other session of the device in the rotation's transaction, and the route then closes the device's event connections with `SESSION_ENDED` (the caller's client logs in again). Client: after its own rotation the link drops the session it rotated with, so the next call logs in with the new key; local peer sessions end with the engine restart `KeysRotated` asks for (the FFI restarts at once). A contact's `ContactCertRotated` closes a live peer session that still runs on the old transport key (`EngineControl::peer_cert_rotated`). Tests: server `api::certs::rotation_revokes_the_devices_other_sessions`, `engine::tests::a_contacts_rotation_closes_its_session_on_the_old_key`, and an assertion in `synk-link-tests` `rotation_is_learned_and_transfers_continue_and_a_new_device_key_is_blocked` (not run here: Docker suites skipped for disk space). Residual: the calling session itself stays valid until it expires (as the review recommends); the client no longer uses it.

### L6 — Android Auto Backup includes the engine's data (CONFIRMED manifest; backup contents SUSPECTED)
- **Where:** `app/android/app/src/main/AndroidManifest.xml:18-21`. `<application>` has no `android:allowBackup`, `fullBackupContent`, or `dataExtractionRules`, so the default `true` applies.
- **What is backed up:** the engine directory lives under `getApplicationSupportDirectory()` (`app/lib/engine/engine_start.dart:56-58`, the app's files directory). Auto Backup and device-to-device transfer would carry:
  - the wrapped key items;
  - `contacts.cbor` (pins);
  - transfer state (file names, manifests, wrapped content keys);
  - history (names, notes).
- **Why it matters:** keys are useless elsewhere (non-exportable Keystore wrapping key; on restore they fail with `AEADBadTagException` and are deleted), but file names, notes, and the contact graph leave the device. SPEC §5 and the skill rule out backup of identity material.
- **Fix:** set `android:allowBackup="false"`, or add `dataExtractionRules`/`fullBackupContent` that exclude the engine directory and the keys.

- **Status: Fixed (2026-11-14, code complete).** `android:allowBackup="false"` plus `android:dataExtractionRules="@xml/data_extraction_rules"`, which excludes every domain (root, file, database, sharedpref, external, device_*) from both `<cloud-backup>` and `<device-transfer>`. `allowBackup="false"` alone is not enough on Android 12+ with targetSdk ≥ 31: some devices still run device-to-device transfers. Checked in the merged release manifest.

### L7 — the release APK is signed with the debug key (CONFIRMED)
- **Where:** `app/android/app/build.gradle.kts:43-44`; `.github/workflows/build.yml:152-157` builds `--release` with it.
- **Scenario:** every CI runner has a fresh debug keystore, so APKs from different runs cannot update each other. A tester who updates must uninstall, which deletes the Keystore device key and the identity (no recovery). The APK also carries no stable publisher identity to check a download against.
- **Fix:** sign release builds with a release keystore from CI secrets before any distribution (platform-release skill).

- **Status: Fixed (2026-11-14, code complete).** `build.gradle.kts` signs release builds from `app/android/key.properties` (git-ignored) when present; otherwise it falls back to the debug key and warns "the release APK is DEBUG-SIGNED". `build.yml` writes the keystore and `key.properties` from the optional secrets `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` (passed by `release.yml`), else stays debug-signed with a warning annotation. Key creation and secrets: `docs/RELEASING.md` "Android signing". Until the owner adds the secrets, CI APKs remain debug-signed.

## Info

- **I1 — secrets not reliably wiped.**
  - `TransportSecret` and `HoldSecret` (`crates/synk-core/src/identity.rs:184-257`) are plain arrays with no zeroize, copied by `to_bytes()`.
  - `SecretBytes::drop` (`crates/synk-core/src/keystore.rs:97-101`) uses a plain loop that the compiler may remove.
  - `WrappedSecretStore` keeps unwrapped items in a plain `HashMap` (`crates/synk-ffi/src/app/keys.rs:243-247`).
  - Fix: use `zeroize` (already a dependency).
- **I2 — `PushTokenRequest` derives `Debug` with the token in clear** (`crates/synk-proto/src/api.rs:463-469`). It is not logged today. Fix: a redacting `Debug`. Push tokens are stored in plaintext on the server because sending needs them (documented).
- **I3 — state files use the default umask** (`crates/synk-core/src/store/file.rs:243,339`). This is harmless in the app's private directory. A `synk-cli --state-dir` on a shared machine exposes names, manifests, and wrapped content keys. Fix: create the directory 0700.
- **I4 — a lost or damaged `contacts.cbor` silently falls back to first-contact trust** (`crates/synk-core/src/link/directory.rs:446-461`). Fix: keep a backup copy, or emit an event when the pin file was unreadable.
- **I5 — names and notes can carry invisible characters.** `sanitize` drops controls and bidi overrides but keeps:
  - zero-width characters;
  - U+2028;
  - long interior spaces (`"photo.jpg      .exe"`).

  Notes are not filtered. This is UI spoofing only, since nothing is auto-opened. Fix: strip category Cf, collapse whitespace runs, and filter notes.
- **I6 — first-contact trust (R12).** The server can substitute a device key at the first connection, and there is no out-of-band fingerprint. This is an accepted design risk, recorded here.
- **I7 — dependency advisories.** `cargo audit` (cargo-audit 0.23.0, 1509 advisories, 566 crates) reports:
  - RUSTSEC-2026-0459 (`libsqlite3-sys` 0.30.1) and RUSTSEC-2023-0071 (`rsa` 0.9.10) are in `Cargo.lock` only through sqlx's optional drivers. `cargo tree -i <crate> --target all -e all` prints nothing, so neither is compiled.
  - `paste` 1.0.15 is unmaintained (RUSTSEC-2024-0436); it is a proc-macro reached via iroh → netwatch → netdev.

  `flutter pub outdated` shows no advisories. Every package is hosted on pub.dev with a sha256 in `pubspec.lock`. `intl: any` is unpinned in `pubspec.yaml` but pinned by the lock file.
- **I8 — relay admission costs a database query per stranger** (`server/src/relay.rs:206-246`):
  - The per-key connect limit is keyed by the attacker-chosen endpoint id.
  - The per-IP limit applies only with `SYNK_TRUST_FORWARDED_FOR`, which the production Caddy setup provides.
  - A direct deployment should rate-limit at the firewall, as PROTOCOL §8.2 already says.
- **I9 — the Android device key has a 10 s time-bound auth window** (`app/packages/synk_platform_keys/android/.../SynkPlatformKeysPlugin.kt:205-216`, `:528`). Any recent unlock lets the app sign without a further prompt; this includes the device lock screen and the app-lock prompt. The exposure is in-process only, and the window is chosen so that one prompt covers registration.
- **I10 — macOS quarantine of received files is not verified (SUSPECTED fine).** The Release build is sandboxed (`app/macos/Runner/Release.entitlements`), and files created by sandboxed apps are expected to carry `com.apple.quarantine`. "Open" goes through `launchUrl(Uri.file(path))` (`app/lib/platform/file_actions.dart:60`). Check `xattr -p com.apple.quarantine` on a received file in the test list, so that a received `.command` cannot run without a Gatekeeper prompt.

## Answer: can a release build use the insecure software keys?

**No (CONFIRMED).**
- **Rust:** `SOFTWARE_KEYS_AVAILABLE = cfg!(any(debug_assertions, feature = "insecure-dev-keys"))` (`crates/synk-ffi/src/app/keys.rs:41`); `crates/synk-ffi/src/app/mod.rs:206` refuses software mode otherwise. The workspace `[profile.release]` does not turn debug assertions on.
- **Cargokit:** builds with `--release` for Flutter release and profile (`app/rust_builder/cargokit/build_tool/lib/src/builder.dart:30-31,171`). It adds extra flags only from a `cargokit.yaml` next to the crate, and none exists (`crates/synk-ffi/` has `Cargo.toml`, `build.rs`, `src`). No `.cargo/config.toml` exists either.
- **Build scripts:** `crates/synk-ffi/build.rs` only declares `cfg(frb_expand)`.
- **Repository:** no workflow, `justfile`, Gradle, podspec, or YAML file mentions `insecure-dev-keys` or `SYNK_INSECURE_KEYS`. `.github/workflows/build.yml:100,155` builds `flutter build macos|apk --release` without dart-defines.
- **Dart:** `useSoftwareKeys` also requires `!kReleaseMode` (`app/lib/engine/engine_start.dart:30`).

## Areas examined with no findings

- **Held-file cryptography** (`crates/synk-core/src/engine/hold_crypto.rs`, `crates/synk-proto/src/hold.rs`, `engine/hold_send.rs`, `engine/hold.rs:552-720`):
  - HPKE base mode and suite as documented; `info` binds the hold id and both device keys; the header is sealed once at sequence 0; the content key comes from the exporter.
  - Leaf nonce `0u32 || index`; AAD = domain, index, length, last flag; strict padding.
  - The envelope signature covers hold id, receiver device key, and `BLAKE3(enc || sealed)`, checked against the pinned contact's current certificate.
  - The content-key wrap is bound to transfer, file, and hold. An RNG failure aborts.
  - Seal-once and determinism after a crash: the sealed bytes are stored before the state, nothing is uploaded before both, lost material moves to a new hold id, and every leaf is re-checked against the manifest before sealing. No nonce reuse was found.
  - `cargo test -p synk-core --lib hold_crypto`: 17 passed (RFC 9180 A.2.1 vectors and negative tests).
- **Signatures and identity** (`crates/synk-proto/src/verify.rs`, `identity.rs`, `username.rs`, `crates/synk-core/src/identity.rs`, `keystore.rs`):
  - Fixed layouts with distinct NUL-terminated domain tags; ring P-256 ASN.1 and Ed25519.
  - Certificate checks: self-signature, pin, endpoint id, generation.
  - ASCII-only usernames.
  - `cargo test -p synk-proto --all-features`: 50 passed.
- **Peer protocol** (`engine/session.rs`, `net/mod.rs:166-196`, `link/directory.rs`):
  - Only contact transport keys pass the QUIC hooks, and `Hello` binds the authenticated endpoint id to a certificate under the pinned device key.
  - **`Hello.session`/`replaces`:** only a connection that passed those checks for the same pinned device can replace a session, so only the contact's own device (or a holder of its current transport secret) can do it. No third-party or stale-peer hijack was found.
  - Messages are routed only to the same peer's transfers, and lane requests are bound to peer, file, and ranges (`send.rs:1860-1900`).
  - A key change blocks the contact until it is removed, and pins are durable before use.
- **Untrusted input:**
  - Frame length is checked before allocation (`codec.rs`), and `FrameHeader` is validated.
  - Leaf and manifest frame position and length are checked before reading (`receive.rs:3380-3410, 3567-3640`).
  - zstd: one frame, bounded, exact-length decode (`compress.rs:256-280`).
  - Offers: count, leaf size, `MAX_FILE_SIZE`, checked total; low free space leads to Defer.
  - Held headers are validated, and pending headers have a memory cap.
  - Peer `IndexSet`s are clamped (`send.rs:191-208`), and the chunk arithmetic is bounded.
  - Share-target intake accepts `content://` only, excludes Synk's own provider, and keeps only the display name's last segment (`SynkPlatform.kt:231-268`).
- **Integrity:**
  - Every leaf is verified before it is written: on lanes, and on the held route after the AEAD (`receive.rs:2761-2782`, `hold_recv.rs:130-140`).
  - Manifests are checked against the root before use and again at start.
  - The whole file is re-hashed before the no-replace move (`receive.rs:3170-3260`, `files.rs:297-355`), and recovery trusts nothing unverified.
  - The MediaStore publish compares SHA-256 of the bytes written and read back under `IS_PENDING` (`SynkPlatform.kt:322-380`).
  - Sender-side Delivered on the held route: M1.
- **Server:**
  - Challenges: atomic single use (`UPDATE … WHERE used_at IS NULL RETURNING`), bound to purpose and subject, with expiry (`server/src/db/challenges.rs`). Registration requires generation 1; rotation requires the same device key and generation +1.
  - Sessions: 256-bit tokens from ring, stored as SHA-256; `Authed` is on every route except the challenge, register, and login calls and `/healthz`. The WebSocket is authenticated before the upgrade, with 4 KiB client frames.
  - Invites: tokens hashed with a domain tag, `FOR UPDATE` on accept, refusals logged without the token.
  - Holds: role checks (404 for strangers), exact `Content-Length` before reading, a single aligned `Range` with checked arithmetic, and a quota under a lock (`server/src/routes/holds.rs`).
  - Client IP: rightmost `X-Forwarded-For`, IPv6 bucketed by /64 (`client_ip.rs`). The rate limiter prunes its map.
  - SQL is static (the one `format!` adds only `FOR UPDATE`). The release job runs in one transaction (`db/devices.rs:211-277`).
  - Logs carry device row ids only, and the request log records route templates only. FCM JWT: RS256 with ring, https token URI.
- **Route → rate limit** (code checked against PROTOCOL §8.2):

  | Route | Limited by |
  |---|---|
  | register challenge, register | IP |
  | login challenge, login | IP + transport key |
  | certs challenge, certs | device |
  | contact add | IP + device per hour + device per day |
  | contact list, remove; invite list, cancel | device (shared) |
  | invite create | device |
  | invite preview, accept | IP + device |
  | hold create | device |
  | every other hold call | device |
  | presence PUT, GET | device |
  | events | device |
  | push token | device |
  | relay connect | key (+ IP behind a trusted proxy) |
  | push wake | 1 per 30 s per device |
  | `/healthz` | none |
- **Platform:**
  - Android: only `MainActivity` is exported. The FileProvider covers the save folders only (`res/xml/file_paths.xml`). The FCM service is not exported. Logs carry exception class names only.
  - Keystore device key: P-256, SHA-256, user authentication with strong biometric or device credential, `setInvalidatedByBiometricEnrollment(false)`, StrongBox with a TEE fallback.
  - Wrapping key: AES-GCM in the Keystore with no user auth and a Keystore-chosen IV. **Unwrap maps to "invalidated" only on a missing wrapping key, `AEADBadTagException`, or `KeyPermanentlyInvalidatedException`** (Kotlin `:342-362`; Swift `:283-299`, where a locked Keychain is "unavailable"). A transient error therefore does not delete key items (`crates/synk-ffi/src/app/keys.rs:285`).
  - macOS: the Secure Enclave key uses `.privateKeyUsage + .userPresence`, `WhenUnlockedThisDeviceOnly`, and a fresh `LAContext` per sign. The sandbox entitlements are minimal.
- **Deploy:**
  - Caddy terminates TLS with HSTS and a strict CSP; the apex (invite token) has no access log, and `Authorization` is redacted in API logs.
  - The invite page keeps the token client-side and never uses `innerHTML`.
  - Postgres is not published, and the database password is required.
  - No secrets are committed: `deploy/local/local.env` holds labelled placeholders, the PEM text in `server/src/push.rs` is a test constant, and `.gitignore` covers `.env*`, `*.jks`, and `google-services.json`.
- **Client logs and tokens:** no keys, tokens, nonces, or signatures appear in `crates/synk-core/src/link/` or `crates/synk-ffi/src/` logs. `Nonce`, `InviteToken`, and `SessionToken` print `<redacted>`.

## Not examined

- **iOS:** not a target in v1.
- **Generated bindings and cargokit internals beyond build flags:** generated or vendored code.
- **Behaviour on real devices:** StrongBox, BiometricPrompt, the Secure Enclave path in use, quarantine (I10), and Auto Backup contents (L6). These need hardware or a built app and belong on the deferred test list.
- **Third-party crate internals** (`hpke`, iroh, noq): not audited. The `hpke` choice is covered by PROTOCOL R2.

## Prioritised fix list

1. **M2** — gate the macOS fallback device key in the Keychain with a `.userPresence` access control (or a `SecKey`), and record which path is in use.
2. **M1** — receiver-signed delivery receipts for the held route (protocol, server, engine).
3. **L5** — revoke the device's other sessions on rotation.
4. **L2** — take the rollback floor from the directory's generation, and restrict keys vouched for only by presence.
5. **L6** — exclude the engine data from Android backup.
6. **L7** — release signing key before any distribution.
7. **L1** — fix the leading-dot trim in `sanitize`, with tests.
8. **L3** — bounded per-session control queue.
9. **L4** — refuse `http://` server URLs in release builds.
10. **I1–I5, I8–I10** — zeroize secrets, redact `PushTokenRequest`, make the CLI state directory 0700, add a pin-file loss event, filter invisible characters, check quarantine on a real build.
