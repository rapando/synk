# Synk specification

Status: approved by the owner on 2026-11-13.

## 1. Goals

- Send files between devices in a chat-style UI, directly device to device whenever both are online.
- Be fast on bad networks; every transfer resumes after network loss, app kill, or reboot.
- Hold a file on the server for 24 hours when the receiver is offline, then delete it.
- One username per device, unlocked with the device's native authentication.

Primary use: the owner's Mac (arm64) ↔ the owner's Android phone, plus a few invited people.

## 2. Non-goals (v1)

- Windows, Linux. iOS: only local builds to the owner's own iPhone with a free Apple ID; store distribution, push and https invite links wait for a paid Apple Developer account.
- Store distribution. Builds are installed directly on the owner's devices.
- Group sharing (Swarms), free-standing text chat, multi-device accounts. Account recovery other than the administrator-approved username recovery in §5.
- Light theme. Lossy compression or re-encoding of any kind.
- Server-side content access of any kind.

## 3. Stack

| Part | Choice |
|---|---|
| Engine | Rust (toolchain pinned in `rust-toolchain.toml`), tokio, iroh (QUIC), BLAKE3, zstd |
| Server | Rust, axum, PostgreSQL (sqlx), S3-compatible object storage, iroh relay |
| App | Flutter (macOS arm64, Android), Riverpod, flutter_rust_bridge |
| Native | Swift (macOS), Kotlin (Android) for keys, unlock, background, share targets |
| Hosting | Vultr: one VM, region nearest East Africa (expected Johannesburg; confirm object-storage availability) |

Exact versions are chosen as latest stable by the scaffold and spike tasks and recorded here in §11. iroh is used only inside `synk-core::net`; the one exception is the server's relay module, which imports `iroh-relay`. The wire protocol, key scheme, and server API are specified in `docs/PROTOCOL.md`.

## 4. Architecture

```
crates/synk-proto   wire types + protocol version; shared by engine and server
crates/synk-core    identity, connections, chunking, verify, resume, compression, routes, crypto for held files
crates/synk-ffi     thin flutter_rust_bridge surface over synk-core
crates/synk-cli     drives the engine from a terminal (tests, benchmarks)
server/             registry, login, contacts/invites, presence, relay, hold store, push
app/                Flutter UI + native plugins
deploy/             container and reverse-proxy config for Vultr
tests/net/          network profiles and benchmark harness
```

The UI holds no transfer logic. It calls `synk-ffi` and renders the engine's event stream. The server never sees plaintext or private keys.

### Routes

Tried in order; a transfer moves to a better route mid-flight.

1. **Direct, same network** (both devices still need to reach the server to exchange addresses; no server-less LAN discovery in v1)
2. **Direct, internet** (hole punched)
3. **Relayed** via the Synk relay (ciphertext only)
4. **Held**: receiver offline → sender uploads encrypted chunks to the server immediately; if the receiver appears mid-upload, the rest goes direct. Receiver downloads on reconnect. Deleted on confirmed delivery or 24 h after upload completes.

UI vocabulary for routes: Direct, Relayed, Held, Offline.

### Transfer invariants

1. Received file is byte-identical; every chunk verified against a BLAKE3 tree, whole file against the root hash.
2. Resume from the last verified chunk; verified bytes are never re-sent.
3. Resume state is durable (atomic write) on both sides before progress is reported.
4. Partial data lives in `<name>.synkpart`; renamed only after full verification. On Android the engine saves into the app's own external storage; the verified file is then copied to the public `Download/Synk` (MediaStore), the copy is checked against the original, and only then is the original deleted (§11, task 17).
5. Memory use does not grow with file size.
6. Compression is zstd, per chunk, lossless, skipped when a sample shrinks < ~5%. Hashes cover uncompressed bytes. Applies to direct and relayed transfers; held data is stored uncompressed in v1.
7. Multiple QUIC streams per file; stream count and request size adapt to measured loss and RTT; the 256 KiB verification leaf is fixed.
8. When the OS stops the app, a transfer becomes Paused, never Failed.

### Guest receive (same network, sender without Synk)

*Proposed 2026-11-25; not built. Wire details: PROTOCOL §13. Threats: `docs/GUEST_RECEIVE_THREATS.md`.*

A person can let someone without Synk send them files from a phone or computer browser. It works only when both devices are on the same local network, and the server is not involved at all: the app serves the sending page itself.

- **Start and stop:** "Receive from anyone" (on Add a person) starts a listener on the device's local-network address and shows a link and QR code. It is offered only while the device is on a local network (Wi-Fi or Ethernet); otherwise the screen says "Connect to Wi-Fi to receive from anyone" and shows no link. Stop, quitting the app, or losing the network ends the link. A link never survives an app restart. Both the receiving screen and the page say "Use this only on a network you trust."
- **Link:** `http://<local address>:<port>/g/<token>#k=<key>`. The token is 128 bits of randomness; the key is 256 bits and lives only in the URL fragment, which browsers never send. The page shows the owner's username ("Send files to @name").
- **Window:** for 15 minutes after the link is shown, the guest may start new batches of files, as many as they like. After that no new batch starts; batches already allowed finish.
- **Same network only:** a connection is accepted only from an address inside the subnet of the one interface the link was made on (private IPv4 ranges only; VPN, virtual and sharing interfaces are never used). Anything else gets the same "link has ended" answer as an expired link. There is no relay, no hold, no internet route and no fallback.
- **Approval:** every batch needs Allow on the receiving device before any byte is written. Decline ends that batch. The prompt appears only while the app is unlocked, and notifications never contain file names.
- **Guest:** shown as "Guest · Not verified" in People for the life of the app session. A guest is never matched to a contact or username, and the file bubbles use the normal wording; the route is Direct.
- **The page stays open:** nothing is stored anywhere but the receiving device, so the sender's browser page must stay open until the last byte is received. If the page closes or the network drops, the files are Paused. If the same page is still open and comes back within 30 minutes, sending continues from the last acknowledged chunk. A page that was reloaded must start again, because its key is removed from the address bar. Otherwise partial data is removed and the files show Expired. No transfer state survives an app restart.
- **Encryption:** browsers do not offer their built-in crypto to plain HTTP pages, so the page encrypts every chunk itself in WebAssembly (XChaCha20-Poly1305, random nonce per chunk) with keys derived from the link key. Every request and answer also carries a keyed check, so a device that only listens cannot cancel, disturb or forge a transfer. A device that sniffs the Wi-Fi sees sizes and timing but not names or contents. This gives confidentiality only: anyone holding the full link can send, and the receiver cannot tell guests apart. Whether plain HTTP is acceptable at all is an open decision (PROTOCOL §13.8).
- **Integrity:** invariants 1 to 3 apply in an adapted form. Each chunk (4 MiB by default, chosen by the receiver and read by the page from `info`; 64 KiB to 16 MiB allowed) is authenticated by the cipher, and the whole file is checked against the BLAKE3 root the sender computes while sending, before the `.synkpart` file is renamed. There is no leaf manifest; the batch has a sealed file list. Resume works only while the sending page stays open.
- **Server and reports:** guest transfers are not reported to the server and never touch it. The "keep" rules of §5 (reports for the administrator) do not apply to them.
- **Limits (proposed, configurable):** 2 GiB per file, 100 files per batch, 5 GiB received per link (declared sizes alone do not count, and a cancelled or expired batch gives its share back). Free disk space is checked before Allow is offered.

## 5. Identity and trust

- **Device key:** generated on first launch in secure hardware (Android Keystore/StrongBox; macOS Secure Enclave). Non-exportable. Gated by biometrics with device-credential fallback. Adding or changing a fingerprint or face does not reset the identity. On macOS, if Secure Enclave keys are unavailable without a paid developer team, fall back to a Keychain key gated by Touch ID/password and record that in §11.
- **Transport and hold keys:** the hardware key type (P-256) cannot be the engine's network identity, so the device key signs a certificate for two software keys stored encrypted at rest: an Ed25519 transport key (network identity, login) and an X25519 hold key (decrypting held files). Contacts pin the device key and accept the other two only through that certificate.
- **Registration:** username (unique, case-insensitive, 3–24 chars of `a-z 0-9 . _`) + public key, proven by signing a server nonce.
- **Login:** challenge–response per session, signed by the certified transport key so background work (reconnects, held downloads) needs no unlock prompt. The hardware device key signs registration and key rotation. No passwords.
- **App lock:** native unlock on open and after 5 minutes in background. Running transfers continue while locked.
- **Recover username (admin-approved).** A device whose data was wiped has lost its key and cannot log in; its username is still taken. The app offers "Recover username": the server records a request with the new device's hardware fingerprint, and the administrator compares it with the fingerprint stored at registration in the dashboard and approves or rejects. On approval the username belongs to the new device key (the account row, contacts list and invites stay; sessions, push token and files held for the old key are deleted). Contacts see the key-change warning and must remove and add the person again. Nothing is recovered without the administrator. A username is still released after 90 days without a login. Details: PROTOCOL §3.3 "Recover username", §8.2.
- **Approval:** the person running the server approves every new account before it can be used (`SYNK_REQUIRE_APPROVAL`, on by default). Registration succeeds and the app shows "Waiting for approval" until then; a pending, rejected, or disabled account cannot add people, use invites, send or receive files, or use the relay, and others cannot find it. The administrator approves, rejects, disables, and enables accounts on a small web dashboard at `/admin` on the API host (`SYNK_ADMIN_PASSWORD`). Details: PROTOCOL §8.2 "Account approval", "Admin dashboard".

### Contacts

Only connected contacts can send to each other. A connection is created in one of two ways:

- **By username:** A adds @B. Nothing is sendable until B also adds @A. Until then A sees @B under Waiting and B sees nothing.
- **By invite link:** A creates a link (`https://<domain>/i/<token>`, with `synk://i/<token>` as the app-only form). Single use, expires after 7 days, cancellable. When B opens it in Synk (after choosing a username if new) and taps Connect, both are connected at once. The owner will buy a domain; until then it is a config value (`SYNK_PUBLIC_DOMAIN`) and only the `synk://` form is usable.

Each side pins the other's public key at connection time. A username presenting a different key later is blocked with a warning.

**Saved devices ("my devices"):** a contact marked as mine on both sides. Shown pinned in Chats; transfers between them are accepted automatically. Other contacts' incoming files are also accepted automatically (they are already trusted by the mutual-add rule), subject to the mobile-data rule.

**Linking your own devices (phones):** each device keeps its own username; nothing merges accounts. On one device, You > Show code displays a QR code of a fresh single-use, expiring invite link (the same `synk://i/<token>` / `https://<domain>/i/<token>` form; the protocol has no separate "my device" intent, so no new wire field). On a phone, You > Scan a code opens the camera, reads that QR, and opens the normal Invite confirmation with "This is my device" already on; nothing is connected until the person taps Connect. Scanning alone never trusts anything. The code's owner is asked "Is @name your device?" when someone connects through the open code, and only "Yes, it's mine" marks it as mine on that side; "No" leaves a normal contact. A code that is not a Synk link is refused ("That isn't a Synk code."). Scan is offered on iOS and Android only; macOS shows the code with "Scan this code from your phone." The camera is used for nothing else (iOS `NSCameraUsageDescription`, Android `CAMERA`), and a denied permission shows a sentence with Open Settings.

### Encryption

- Peer traffic: QUIC/TLS bound to pinned device keys.
- Held files: encrypted by the sender for the receiver's certified hold key before upload; server stores ciphertext and minimal metadata (sender key, receiver key, size, chunk count, timestamps). Filenames and notes are inside the ciphertext. Separately, by the owner's decision, apps report finished transfers to the server for the administrator: file name, type (extension), size, route (Direct, Relayed, Held), duration, average speed, outcome and the other side's username. Reports are sent by the device, are kept for a limited time (default 30 days, placeholder), appear only for transfers a device reported, and never contain file contents or notes. The server still never sees plaintext file contents or private keys.
- Only reviewed crates and platform APIs; no hand-written primitives.

## 6. Server

| Area | Behaviour |
|---|---|
| Registry / login | As §5. Rate limited; lookups resist enumeration. |
| Contacts / invites | Stores add-edges and invite tokens; reports "connected" only when mutual or invite-accepted. |
| Presence / brokering | Tells a connected contact whether the peer is reachable (= connected to the Synk relay) and passes addressing info. Never to non-contacts. |
| Relay | iroh relay for connections that cannot go direct. Authenticated to registered devices. |
| Hold store | Resumable chunk upload/download. Limits: **5 GB per file, 20 GB held per sender** (config). 24 h clock starts at upload completion; incomplete uploads dropped after 24 h idle. Expiry enforced by a sweeper and on every read. Deleted immediately on confirmed delivery. |
| Wake-up | Android: FCM data message with an opaque id (free Firebase project, created by the owner when task 18 starts). macOS: the app keeps a connection while running in the menu bar. |

Data model (PostgreSQL): `devices(username, public_key, created_at, last_login_at)`, `contact_edges(from_key, to_key, created_at)`, `invites(token_hash, owner_key, expires_at, used_by, used_at, cancelled_at)`, `held_files(id, sender_key, receiver_key, size, chunk_count, uploaded_chunks, completed_at, expires_at, delivered_at)`, `push_tokens(device_key, platform, token)`. Object storage holds chunk ciphertext keyed by `held_files.id`. Additional columns and the `sessions` and `challenges` tables are listed in PROTOCOL.md §12 (P3); the server never receives plaintext chunk hashes.

## 7. App

Visual style from `designs/synk_protocol/DESIGN.md`; structure and wording from the approved review artifact (https://claude.ai/artifact/Kp78MfbpAdc6YCoP67wFc2) and the `synk-ui` skill, which override the Stitch screens.

Screens: Set up (one muted notice above Continue: the server operator can see the name, type, size and speed of files sent or received, never their contents; shown only here) · Chats (My devices pinned, People) · Add a person (username, invite link, Waiting list, and on the Mac "Receive from anyone") · Invite confirmation · Conversation · Transfer details (sheet; side panel on desktop) · Transfers (Active, Waiting, Done today) · You (username + code, saved devices, Scan a code on phones, settings) · macOS two-column layout.

Rules: three tabs (Chats, Transfers, You); one status line per file; telemetry only in Transfer details; file states are Sending, Receiving, Paused, Held · N h left, Delivered, Saved, Expired, Failed, Cancelled (muted; the sender's bubble offers Send again); cyan = motion or primary action, emerald = done, amber = waiting, rose = failed; dark only.

Behaviour:
- A send is one or more files plus an optional note (≤ 500 characters). No text-only messages.
- Phones (Android, iOS): the attach button offers "Photos and videos" (system photo picker, several at once, no photo-library permission) and "Files". Originals are sent untouched (HEIC stays HEIC, MOV stays MOV) under their own names; the extension stays locked in the rename field. A picked item is staged as a plain file in app storage until its send ends (iOS: renamed from the picker's temporary file, no extra copy; Android: copied after a free-space check, refused with "Not enough free space to prepare these files" when short). A "Preparing" sheet with Cancel shows while the picker's copy runs. Desktop offers Files only. No thumbnails in the tray yet (extension labels). Share target: Android lists "Send with Synk" for any file; iOS lists Synk as "Copy to Synk" for files (document types `public.item`/`public.data`, rank Alternate, so never the default opener; no extension and no App Group, which a free Apple ID cannot sign). Either way the person picks a contact, then the files wait in that chat's tray. On iOS a file opened in place from Files is read where it is (security-scoped); a copy iOS made into the app is renamed into the staging folder. The Photos share sheet does not list Synk on iOS until a paid account allows a Share extension.
- Guest receive (Mac app; SPEC §4 "Guest receive"): "Receive from anyone" on Add a person opens the receive sheet and starts the link. The sheet shows the QR code, the link, a 15-minute countdown ("14:32 left"), **Copy link** (the only primary action), Stop (a text action) and "Use this only on a network you trust." With no Wi-Fi or Ethernet address it shows only "Connect to Wi-Fi to receive from anyone" and Try again, never a link. When the window is over or the link ended it says "This link has expired" with New link. Closing the sheet does not stop the link; Stop does. The entry is offered on macOS only for now.
- Guest approval: each batch a guest offers opens "Allow these files?" over whatever is showing: the device label as the guest's claim ("Says it is"), the sender's address, the file count and total size, up to five cleaned names ("and N more"), **Allow** (primary) and Decline. It cannot be dismissed without an answer, appears only while the app is unlocked (it waits for the unlock), and closes by itself when the guest cancels or the link ends. Declining writes nothing and the receive sheet says "Declined N files from <device>." If the files no longer fit, Allow says so and the question stays. No notification is posted for a waiting batch; if one is ever added it must not name files.
- Guest row: once a guest's batch is allowed, People shows a **Guest** row (never matched to a contact) whose line reads "Not verified · <file> · <state>"; it opens the Guest conversation: header "Guest" with "Not verified · Direct", file bubbles with the normal single status line (Receiving, Paused, Saved, Failed, Expired), no composer, no pause, cancel or send again (the page must stay open). Transfer details show Direct. The row keeps the newest 10 guest sends of this app run and is gone after a restart.
- Albums (approved by the owner): a shared album such as "Family" is a named group of the owner's connected contacts; every member can send files into it. The owner (creator) creates, renames, changes the members and deletes it; deleting removes it for everyone. Anyone else can leave, which removes it only on their device and tells the owner. Names are 1–40 characters, trimmed. Several albums can exist; at most 2 can be pinned, and a pin is a per-device preference that is never shared. When sending to a person the sender may file the send in an album that both of them are in: the same send then also goes to every other member as a separate transfer (an album-only copy, hidden from chats on the sender's device). The files travel exactly as any other send. A member who is not one of the viewer's contacts appears as plain text. Members who are offline catch up when they next connect. PROTOCOL §4.6 has the rules.
- Mobile data: files over 100 MB ask once per send ("Send now" / "Wait for Wi-Fi"); smaller files just go.
- History is local (SQLite), kept until the user deletes it. Received files are saved to Downloads/Synk by default.
- Android: foreground service with progress notification during transfers; "Send with Synk" share target.
- macOS: drag-and-drop to send, menu-bar item keeps the engine alive when the window is closed, App Nap prevented during transfers.

## 8. Key flows

1. **First launch:** choose username → native unlock creates key → registered → Chats.
2. **Connect:** share invite link → other person opens, confirms → both see each other in Chats.
3. **Send, both online:** pick files (+ note) → direct or relayed transfer → Delivered.
4. **Send, receiver offline:** upload to hold store starts at once → bubble shows Held · N h left → receiver wakes, downloads, verifies → Delivered; server copy deleted.
5. **Interruption:** network drops or app is killed → Paused → resumes automatically from the last verified chunk when possible.
6. **Expiry:** unclaimed at 24 h → Expired on the sender, with Send again.

## 9. Testing

- Engine: unit, property, and fault-injection tests (see `network-testing` skill: 8 network profiles, 8 fault cases).
- Server: integration tests against real PostgreSQL and a local S3-compatible store, driven by `synk-cli`, with an injectable clock.
- App: golden tests per screen state; manual run on the Mac and a real Android phone.

## 10. Definition of done (v1)

1. Release builds run on the owner's Mac and Android phone against the Vultr server.
2. Two devices connect by invite link and by mutual username add.
3. A 5 GB file transfers Mac → Android and back, byte-identical, surviving ten link cuts and one app kill on each side.
4. A file sent to a powered-off phone arrives after it boots; an unclaimed file is absent from storage after 24 hours.
5. On every network profile, throughput targets agreed in the tuning task are met with no corruption.
6. Security review has no open critical or high findings.

## 11. Recorded versions and platform findings

_Filled in by the scaffold and spike tasks._

### Versions (scaffold, 2026-11-13)

| Tool | Version | Pinned in |
|---|---|---|
| Rust | 1.99.1 (edition 2024) | `rust-toolchain.toml`, workspace `rust-version` |
| Flutter | 3.50.0 stable | `app/.metadata` (record only) |
| Dart | 3.14.0 | `app/pubspec.yaml` `sdk: ^3.14.0` |
| flutter_rust_bridge | 2.13.0 (crate, Dart package, codegen binary) | root `Cargo.toml` `=2.13.0`, `app/pubspec.yaml` |
| Android SDK | compileSdk 36, targetSdk 36, minSdk 24 (Flutter defaults); build-tools 36.0.0 | `flutter.*` in `app/android/app/build.gradle.kts` |
| Android NDK | 28.2.13676358 (Flutter default; cargokit installs it via sdkmanager on first build) | `flutter.ndkVersion` |
| Gradle / AGP / Kotlin | 9.5.0 / 9.3.1 / 2.4.20 | `app/android/gradle/wrapper`, `app/android/settings.gradle.kts` |
| JDK | 21 or newer to run Gradle (CI: Temurin 21). Bytecode targets Java 17. AGP 9.3.1's lint uses JDK 21 APIs: on JDK 17 release builds fail in `lintVitalAnalyzeRelease` (2026-11-14). The developer machine's `flutter config --jdk-dir` still points at Homebrew `openjdk@17` and must move to JDK 21+ (Temurin 27 is installed and passes lint) | `.github/workflows/build.yml`, developer machine |
| Xcode | 27.2 (27B52), macOS 27.0 host | developer machine |
| CocoaPods | 1.17.0 | developer machine |

### Platform findings

- **Bridge build glue:** `app/rust_builder/` is the flutter_rust_bridge 2.13.0 template plugin with cargokit. Cargokit names the native library after the Cargo **package** name (`lib<package>.a` / `.so`) and builds with `-p <package>`, so the FFI package is named `synk_ffi` (underscore) to match its lib name. A hyphenated package name makes cargokit find no artifact ("Unable to find bundle for dynamic library" on macOS). The directory stays `crates/synk-ffi`.
- **macOS:** cargokit links the Rust static library into the `synk_ffi` pod framework with `-force_load`; the app bundle ships `Frameworks/synk_ffi.framework`. Flutter warns the plugin has no Swift Package Manager support; CocoaPods works today, SPM adoption is a later task before Flutter makes it an error.
- **Android:** cargokit builds `libsynk_ffi.so` per ABI (arm64-v8a, armeabi-v7a, x86_64) with the NDK above; the first build installs that NDK.
- **Toolchain:** cargokit runs `rustup run stable cargo …`, which bypasses `rust-toolchain.toml` for app builds. Keep the `stable` toolchain at the pinned version (1.99.1 today) on build machines.

### Versions (protocol spike, task 2, 2026-11-13)

Details and reasons in `docs/PROTOCOL.md` §0–§2.

| Crate | Version | Pinned in | Use |
|---|---|---|---|
| iroh | =1.4.1 (default features minus `metrics`) | root `Cargo.toml` | Endpoint, QUIC/TLS, hole punching; only in `synk-core::net` |
| iroh-relay | =1.4.1 (`server`) | root `Cargo.toml` | Self-hosted relay (server, task 8); spike feature only for now |
| blake3 | 1.8.7 | root `Cargo.toml` | Leaf tree via `blake3::hazmat` |
| ciborium | 0.2.2 | root `Cargo.toml` | Peer wire encoding (CBOR) |
| serde / serde_json | 1.0.229 / 1.0.154 | root `Cargo.toml` | Wire types; server API JSON |
| tokio | 1.54.1 | root `Cargo.toml` | Engine runtime |
| hpke / chacha20poly1305 | =0.15.1 / =0.11.0 | root `Cargo.toml` (task 10) | Held-file encryption (`synk-core` engine `hold_crypto`) |
| iroh-blobs | 0.105.0 | not used | Rejected (`docs/PROTOCOL.md` D5) |

### Protocol findings

- **Identity:** iroh 1.4.1's endpoint identity is an in-process Ed25519 `SecretKey`; no external signer. Hardware P-256 keys cannot be the network identity, so the device key certifies an Ed25519 transport key and an X25519 hold key (`DeviceCert`).
- **Relay:** iroh-relay 1.4.1 hands the handshake-proven endpoint id to `AccessControl::on_connect`; the spike's self-hosted relay admitted a listed id and refused an unlisted one ("not a registered device").
- **Routes:** a connection dialled by endpoint id + relay URL started relayed and switched to a direct path within the same connection (hole punching), with no application involvement.
- **iroh-blobs:** 0.105.0 states it is not production quality; Synk uses its own BLAKE3 leaf tree (256 KiB leaves) whose root equals plain `BLAKE3(file)`.
- **Android:** `synk_ffi` (aarch64, armv7, x86_64) and `synk-cli` (aarch64) cross-build with iroh using NDK 28.2 clang at API 24; not yet run on a device. On Android the platform layer must call `Endpoint::network_change()` from connectivity callbacks.
- **macOS:** iroh's `fast-apple-datapath` feature uses private `sendmsg_x`/`recvmsg_x`; acceptable for direct distribution, disable for any App Store build.

### Device key and unlock (task 14, 2026-11-14)

Native code: `app/packages/synk_platform_keys` (one MethodChannel, `dev.synk/platform_keys`). Code complete; not yet run on a device.

- **macOS path in use: Secure Enclave.** The ad-hoc signed build (`CODE_SIGN_IDENTITY = "-"`, no team) creates the device key with CryptoKit `SecureEnclave.P256.Signing.PrivateKey(accessControl:)`, access control `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `.privateKeyUsage` + `.userPresence` (Touch ID or login password; not tied to the current biometry set). CryptoKit returns the key as an SE-encrypted blob, so no keychain-access-group entitlement is needed. Checked on this Mac (Apple silicon, macOS 27.0) with an ad-hoc signed probe: Secure Enclave available, key created and reloaded, public key 65 bytes; checked again in the sandbox with the release entitlements (2026-11-15, v0.3.0 finding below), where the key's blob is stored in the login Keychain. The Keychain fallback (a non-extractable Keychain `SecKey`, below) is compiled in and used only if the Secure Enclave refuses; the log line "device key created in …" says which.
- **macOS Keychain fallback key (security review M2, 2026-11-14):** when the Secure Enclave refuses, the device key is a P-256 `SecKey` created by `SecKeyCreateRandomKey` (`kSecAttrIsPermanent`, `kSecAttrIsExtractable = false`, tag `dev.synk.platform-keys.device-key`) and signs through `SecKeyCreateSignature` with the one evaluated `LAContext` (one prompt per call). Raw key bytes are never stored. Entitled build: data-protection Keychain, access control `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `.userPresence`, so the Keychain itself requires Touch ID or the password. Ad-hoc build: the data-protection Keychain returns errSecMissingEntitlement (-34018) and the file-based Keychain cannot hold a `SecAccessControl` (TN3137), so the key lives in the login Keychain, non-extractable (checked with an ad-hoc probe on this Mac: `SecKeyCopyExternalRepresentation` and `SecItemExport` refuse with -25316; `kSecAttrIsExtractable` must be set at the top level of the generation attributes, the file-based Keychain ignores it in `kSecPrivateKeyAttrs`), usable silently only by the creating app's code signature (default ACL; another process needs the user's approval in a Keychain prompt and can then sign but never copy the key), and user presence is enforced by the app's LocalAuthentication prompt. A record from the old raw-key fallback reads as invalidated and the user re-registers. The log line "device key created in the Keychain (fallback, …)" names the keychain.
- **Android backup (security review L6):** `android:allowBackup="false"` and `dataExtractionRules` excluding every domain from cloud backup and device-to-device transfer; keys, engine state, and preferences never leave the device.
- **macOS Keychain:** the data-protection Keychain (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) fails with `errSecMissingEntitlement` (-34018) in an ad-hoc build, so the device-key blob and the AES-256-GCM wrapping key live in the login Keychain (generic passwords, service `dev.synk.platform-keys`); the plugin switches to the data-protection Keychain automatically once the build is entitled (team signing). The plugin finds out with a **write** (adds and deletes an item `probe`): on macOS 27 a data-protection *read* (`SecItemCopyMatching`) answers errSecItemNotFound (-25300) in an unentitled build, and only `SecItemAdd` answers -34018 (see the v0.3.0 finding below). The log line "keychain in use: data-protection|login (probe status …)" says which. No entitlement was added: `keychain-access-groups` needs a provisioning profile, which an ad-hoc build does not have. Login-Keychain items are tied to the app's code signature, and an ad-hoc signature changes with every build, so after a rebuild macOS may ask once for the login password to let the new build read them.
- **macOS signing:** one `LAContext` is evaluated once (`.deviceOwnerAuthentication`) and passed to the Secure Enclave key, so registration's two signatures need one prompt.
- **macOS v0.3.0 Set up failure (2026-11-15, verified).** The released `Synk-0.3.0-macos-arm64.zip` (CI, `macos-26` runner) showed "Set a login password in System Settings to use Synk" on a Mac with a login password and Touch ID.
  - *Build as shipped:* `codesign -dv` → `Signature=adhoc`, `flags=0x2(adhoc)`, `TeamIdentifier=not set`, universal (x86_64 + arm64); entitlements `app-sandbox`, `files.bookmarks.app-scope`, `files.downloads.read-write`, `files.user-selected.read-write`, `network.client`, `network.server`, and `get-task-allow` (added by Xcode's ad-hoc "Sign to Run Locally"); no `keychain-access-groups`. `spctl -a -vv` → rejected (not notarized).
  - *Same signature and entitlements* (ad-hoc probe app signed with the shipped entitlements, macOS 27.0, Apple silicon, Touch ID): Secure Enclave available; `SecureEnclave.P256.Signing.PrivateKey(accessControl:)` with `.privateKeyUsage + .userPresence` succeeds with no prompt and reloads from its blob; Secure Enclave signing works in the sandbox (checked with a key without user presence); data-protection `SecItemCopyMatching` → -25300, `SecItemAdd` → **-34018**; login Keychain `SecItemAdd` → 0; `SecKeyCreateRandomKey` data-protection → -34018, login Keychain → ok; `canEvaluatePolicy(.deviceOwnerAuthentication)` → true. The same probe unsandboxed gives the same results: the App Sandbox is not the cause and stays on.
  - *Failing call:* the Secure Enclave key was created (the owner's run logged "device key created in the Secure Enclave"), then `SecItemAdd` of the device-key record into the **data-protection** Keychain returned errSecMissingEntitlement (-34018), because the old probe (a read) took -25300 to mean "entitled". The plugin answered `unavailable` "could not create the device key: synk_platform_keys.KeychainError 1" (the OSStatus was lost in the NSError bridge), and the app shows every `unavailable` as the login-password notice. The real plugin source compiled into the sandboxed probe reproduces exactly that answer.
  - *Fix:* the write probe above, so ad-hoc builds use the login Keychain. `unavailable` now means only "this Mac cannot authenticate the user" (`LAError.passcodeNotSet`, `.biometryNotAvailable`, `.biometryNotEnrolled`, or `canEvaluatePolicy` false without an error); every other problem (Secure Enclave, Keychain status, `notInteractive`, lockout, a missing plugin) is `failed` with its code (e.g. "could not store the device key: Keychain error -34018"). `DeviceKeyState::Failed` reaches the app as `keyStore`, and Set up on macOS shows "Synk couldn't create its key on this Mac." with the detail in a muted line. With the fix the same sandboxed probe gets `ready` (Secure Enclave), the same key on reload, and a wrap/unwrap round trip. Not verified without a person: the Touch ID prompt, the device-key signature, and registration with the server.
  - *Security:* unchanged. The device key stays a non-exportable Secure Enclave key whose use needs Touch ID or the login password (enforced by the Secure Enclave); the Keychain only holds its SE-encrypted blob, which is useless on another Mac and cannot sign without user presence. Each new ad-hoc build has a new code signature, so macOS may ask once for the login password ("Always Allow") to let it read the Keychain items.
- **Android device key:** AndroidKeyStore alias `synk.device.v1`, EC `secp256r1`, `PURPOSE_SIGN`, `DIGEST_SHA256`, StrongBox when `FEATURE_STRONGBOX_KEYSTORE` is present (falls back to the TEE on `StrongBoxUnavailableException`), `setUserAuthenticationRequired(true)` with a 10-second validity window (API 30+: `setUserAuthenticationParameters(10, AUTH_BIOMETRIC_STRONG | AUTH_DEVICE_CREDENTIAL)`; API 24–29: `setUserAuthenticationValidityDurationSeconds(10)`), `setInvalidatedByBiometricEnrollment(false)`. One BiometricPrompt (androidx.biometric 1.1.0; `BIOMETRIC_STRONG | DEVICE_CREDENTIAL`, on API 28–29 `BIOMETRIC_WEAK | DEVICE_CREDENTIAL` because androidx does not support the strong combination there) opens the window; every signature of the call is made inside it. A time-bound key is not invalidated by biometric enrolment changes; removing the screen lock invalidates it (`KeyPermanentlyInvalidatedException` → re-registration).
- **Android wrapping key:** alias `synk.wrap.v1`, AES-256-GCM, no user authentication, StrongBox when present. Format `0x01 ‖ IV(12) ‖ ciphertext ‖ tag`.
- **App lock:** native unlock (same prompt type) on open and when the app returns to the foreground after 5 minutes or more away; only the UI is locked. Development runs with `--dart-define=SYNK_INSECURE_KEYS=true` (debug builds only) use the software keys and no app lock.

### Background and entry points (task 17, 2026-11-14)

Code complete; built for macOS (debug) and Android (debug APK); not yet run on a device.

- **Android transfer service:** `TransferService`, `foregroundServiceType="dataSync"` with `FOREGROUND_SERVICE` + `FOREGROUND_SERVICE_DATA_SYNC` (required for targetSdk 34+; targetSdk is 36). Runs while a send moves or an incoming held download waits; stops when idle. Notification ("Sending 2 files · 41%", Pause all) on a low-importance channel; `POST_NOTIFICATIONS` (API 33+) is asked once, when the service first starts. Android 15+ limits dataSync services to 6 h per 24 h (reset when the app comes to the front): `onTimeout(int, int)` stops the service within seconds; Android 12+ refuses a start from the background, so the app starts it while in front and again on the next resume. When the OS stops the process anyway, sends are Paused through the engine's durable resume state (invariant 8). A user-initiated data transfer job is the documented alternative if dataSync limits bite.
- **Android process:** the activity shows a cached FlutterEngine that outlives it, so the Dart side (notification text, publishing, Pause all) keeps running while the service holds the process.
- **Android received files:** the engine's save folder is the app's external `files/Download/Synk`; after Saved, the file is copied to MediaStore Downloads `Download/Synk` (`IS_PENDING` while copying), the copy is compared with the original (SHA-256 of both), then the original is deleted. A kill mid-copy deletes the half-written entry and repeats. Android 7–9: `WRITE_EXTERNAL_STORAGE` (maxSdk 28), asked at the first publish; the file is renamed into the public folder (same volume) or copied and checked. Open/Share use the MediaStore URI, else a FileProvider limited to the two `Download/Synk` folders. Cost: a received 5 GB file is copied once (time, and up to 5 GB extra space until the original is deleted).
- **Android files to send:** the engine takes paths and re-opens them after a restart (`source.cbor`), and a content URI cannot be re-opened by path, so picked and shared files are copied into `noBackupFilesDir/outgoing/<uuid>/` (not cleared by the OS, not backed up) and deleted when no send needs them. Only `content://` URIs from other apps are accepted (a `file://` or own-provider URI could exfiltrate private files through a share).
- **macOS:** the window hides on close (app and engine keep running), a menu-bar `NSStatusItem` shows "N active · speed" with Open Synk / Pause all / Quit, and `ProcessInfo.beginActivity(.userInitiated)` holds while sends move (App Nap). Received files go to the real `~/Downloads/Synk` (`files.downloads.read-write`) or a folder chosen on You (`files.user-selected.read-write` + `files.bookmarks.app-scope`; applies from the next start). Picked and dropped files that are sent keep a security-scoped bookmark per transfer id (app-side, shared_preferences); all are resolved before the engine starts.
- **Links:** `synk://i/<token>` on both platforms (Android VIEW filter; macOS `CFBundleURLTypes` + `application(_:open:)`); Flutter's own deep linking is off on Android. The `https://<domain>/i/<token>` Android App Link filter (`autoVerify`) is in the manifest, commented out until the domain exists.
- **Connectivity:** connectivity_plus; cellular = metered (`setMetered`), every change after the first → `networkChanged`. connectivity_plus drops repeats of the same type, so a switch between two Wi-Fi networks is left to iroh's own network monitor.
