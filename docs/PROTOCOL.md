# Synk protocol

Version 1 (`synk_proto::PROTOCOL_VERSION = 1`, ALPN `synk/1`). Written by task 2 on 2026-11-13 from the sources listed in §1 and proved by the spike in §10. The Rust types for everything below are in `crates/synk-proto`; where this document and the crate disagree, fix one of them in the same change.

Sections: 0 Decisions · 1 Evidence · 2 iroh: use or build · 3 Identity and keys · 4 Peer protocol · 5 Chunk scheme · 6 Resume state · 7 Held-file route · 8 Server API · 9 Wire encoding · 10 Spike · 11 Risks · 12 Proposed SPEC changes

## 0. Decisions

| # | Decision | Main reason |
|---|---|---|
| D1 | Pin `iroh = "=1.4.1"` (default features minus `metrics`) and `iroh-relay = "=1.4.1"` (server). Exact pins. | Latest stable on crates.io; the 1.x API differs from older releases, so code was checked against this exact source. |
| D2 | Use iroh as-is for endpoint, QUIC/TLS, hole punching, multipath (relay ↔ direct within one connection), and the relay server. | All present in 1.4.1 and proved by the spike, including relay → direct upgrade mid-connection. |
| D3 | No n0 services: `presets::Minimal`, no pkarr/DNS lookup, no n0 relays, no mDNS in v1. Our server brokers addresses through a custom `AddressLookup`. | Public lookup would publish every device's id and IPs to a third party; contacts-only brokering is a SPEC rule. |
| D4 | Self-host the relay inside the server process with an `AccessControl` that admits only endpoint ids of registered devices. | iroh-relay 1.4.1 authenticates the endpoint id in its handshake and hands it to `AccessControl::on_connect`; spike showed admit and deny. |
| D5 | Do **not** use iroh-blobs. Build our own BLAKE3 leaf tree with `blake3::hazmat`, our own leaf streaming, resume state, compression, and held route. | iroh-blobs 0.105 says it is not production quality, owns its own store (no `.synkpart`), has no per-chunk compression, and cannot share chunk units with the hold store. |
| D6 | Leaves of 256 KiB are the fixed unit of verification, resume, compression, and hold encryption. The *request size* (leaves per request) and lane count adapt; the tree does not. | One tree for all routes; resume granularity fits the `edge` profile (one leaf ≈ 10 s at 200 kbit/s). |
| D7 | Root hash is plain `BLAKE3(file)`; each file's manifest (leaf CVs) is fetched first and verified against the root; each leaf is verified against its CV on arrival. | Standard hash (checkable with `b3sum`); per-leaf verification in any order on any lane. |
| D8 | Hardware device key (P-256) cannot be iroh's identity (Ed25519, in-process key). The device key signs a `DeviceCert` certifying an Ed25519 transport key and an X25519 hold key. | iroh's `SecretKey` is a concrete in-memory Ed25519 key; Secure Enclave is P-256 only; every handshake would need an unlock. |
| D9 | Server login is challenge–response with the **transport key**; the device key (unlock-gated) is used for registration and certificate rotation. | Background work (FCM wake, relay connect, held download) cannot show a biometric prompt. Needs SPEC change P1. |
| D10 | Held files: HPKE (RFC 9180, X25519/HKDF-SHA256/ChaCha20-Poly1305, crate `hpke` 0.15.1) to the receiver's hold key; per-leaf ChaCha20-Poly1305 (`chacha20poly1305` 0.11.0) under an HPKE-exported key, nonce = leaf index; header signed with the sender's transport key. Held data is not compressed. | Standard construction from reviewed crates; resumable and deterministic per leaf; exact sizes let the server enforce quotas up front. |
| D11 | Client ↔ server API: HTTPS + JSON (axum), binary bodies for held objects, a WebSocket for server events. | TCP 443 works where UDP is blocked (exactly when the hold store matters); standard tooling; invite links are HTTPS anyway. |
| D12 | Peer wire: length-prefixed CBOR (`ciborium` 0.2.2) control frames + fixed 24-byte binary headers for data frames. | Self-describing, so adding a field never breaks an old peer; native byte strings; same serde types serve JSON for the API. |
| D13 | Resume state: per-transfer files written with temp-file + fsync + rename + dir fsync; data fsynced before the state that claims it. | No extra dependency; the invariant order is easy to audit. |

## 1. Evidence

Sources read (crate sources from crates.io in `~/.cargo/registry`, git SHA from each crate's `.cargo_vcs_info.json`):

| Crate | Version | What was read |
|---|---|---|
| iroh | 1.4.1 (git d6c6963b) | `README.md`; `src/endpoint.rs` (Builder, `connect`, `accept`, `addr`, `bound_sockets`, `RelayMode`, `RelayStatus::auth_denied_reason`, `network_change`); `src/endpoint/presets.rs` (`Minimal`, `N0`); `src/endpoint/hooks.rs` (`EndpointHooks::before_connect/after_handshake`); `src/endpoint/connection.rs` (`paths`, `path_events`, `remote_id`); `src/address_lookup.rs` + `memory.rs` (`AddressLookup` trait, `MemoryLookup`, mDNS is a separate crate); `src/tls.rs`, `src/tls/resolver.rs`, `src/tls/verifier.rs` (raw public keys, Ed25519 only); `src/test_utils.rs`; `examples/auth-hook.rs`, `listen.rs` |
| iroh-base | 1.4.1 | `src/key.rs` (`SecretKey(SigningKey)`, `PublicKey` = Ed25519), `src/endpoint_addr.rs` |
| iroh-relay | 1.4.1 (git d6c6963b) | `src/server.rs` (`ServerConfig`, `RelayConfig.access`, `AccessControl`, `ClientRequest::endpoint_id` "proven by the relay handshake", `auth_token`, `Limits`), `src/server/http_server.rs` (`RelayService` embedding), `src/main.rs` (allowlist/denylist/http/shared-token access modes), `src/relay_map.rs` (`with_auth_token`) |
| noq / noq-udp | 1.4.0 | stream API (`read_exact`, `write_all`, `finish`), `apple_fast.rs` (`fast-apple-datapath` uses `sendmsg_x`/`recvmsg_x`, resolved at runtime) |
| iroh-blobs | 0.105.0 (git 7a7c410f, released 2026-11-13) | `README.md` ("not yet considered production quality … use iroh-blobs 0.35"), `DESIGN.md` (store layout, crash-consistency), `CHANGELOG.md`, `Cargo.toml` (bao-tree 0.17, redb 4.1, iroh 1.0) |
| iroh-mdns-address-lookup | 0.6.1 | crate metadata (mDNS lookup lives outside iroh) |
| blake3 | 1.8.7 | `src/hazmat.rs` (`HasherExt::set_input_offset`, `finalize_non_root`, `merge_subtrees_*`, `left_subtree_len`; documented for Bao-like protocols) |
| hpke | 0.15.1 | `README.md` (RFC 9180; "nobody has performed a paid audit"; Cloudflare security review of 0.8), `src/setup.rs`, `src/aead.rs` (`setup_sender/receiver`, `seal`, `open`, `export`), `Cargo.toml` features |
| hpke-rs | 0.8.0 | `Readme.md` (libcrux formally verified backend, RustCrypto backend; MPL-2.0) |
| chacha20poly1305 | 0.11.0 | `README.md` (NCC Group audit, no significant findings) |
| ciborium | 0.2.2 | `src/ser/mod.rs`, `src/de/mod.rs` (`is_human_readable() == false`; byte strings grown as read, not pre-allocated from the declared length; recursion limit) |
| ring | 0.17.14 | `README.md` (code from BoringSSL); already in the tree via rustls |

Not verified from primary sources (no network access to docs beyond crates.io): exact release dates other than those in changelogs, and platform documentation for Android Keystore / Secure Enclave key types (stated from the project skills and general knowledge; task 14 must confirm on real hardware).

## 2. iroh: use as-is or build

| Need | Decision | How (iroh 1.4.1 API) |
|---|---|---|
| Endpoint and identity | **As-is**, identity = transport key | `Endpoint::builder(presets::Minimal).secret_key(transport_sk).alpns(vec![b"synk/1".to_vec()])`. `Minimal` only sets the ring crypto provider. |
| QUIC/TLS | **As-is** | Raw-public-key TLS 1.3 (RFC 7250), Ed25519. `Connection::remote_id()` is the authenticated peer transport key. |
| Hole punching, relay ↔ direct | **As-is** | QUIC NAT traversal over the relayed path; a direct path is added to the *same* connection and selected when better (spike run C). No Synk message is needed for Direct ↔ Relayed. |
| Relay | **As-is, self-hosted** | `iroh_relay::server::Server::spawn` in the server process with `RelayConfig.access = Arc<SynkRelayAccess>`; `on_connect(&ClientRequest)` checks `request.endpoint_id()` against current transport keys of registered devices; `on_disconnect` feeds presence. Clients: `RelayMode::Custom(iroh::RelayConfig::new(url, Some(RelayQuicConfig::new(7842))).into())` (as `iroh::test_utils::run_relay_server_with_access` builds it). No auth token needed: the relay handshake already proves the endpoint id. QUIC address discovery (QAD) runs on UDP 7842. |
| Addressing / discovery | **Build (thin)** | `impl AddressLookup for SynkLookup`: `publish(&EndpointData)` → `PUT /v1/presence`; `resolve(id)` → local presence cache fed by `ServerEvent::ContactOnline`, falling back to `GET /v1/presence/{device_key}`. No `PkarrPublisher`, `PkarrResolver`, or `DnsAddressLookup`. |
| Who may connect | **Build (thin)** | `EndpointHooks`: `before_connect` allows only contacts' transport keys; `after_handshake` rejects any remote id that is not a current contact transport key (close code 1). Then `Hello` binds the id to the pinned device key (§4.2). |
| LAN discovery | **Off in v1** | Brokered addresses include LAN IPs, so two devices on one Wi-Fi go direct as long as both reach the server. `iroh-mdns-address-lookup` 0.6.1 could add server-less LAN discovery later; it broadcasts the endpoint id to everyone on the LAN and needs a multicast lock on Android, so it is not in v1 (see P9). |
| Network changes | **As-is + hook** | iroh detects changes on macOS; Android must call `Endpoint::network_change()` from the platform connectivity callback (iroh docs say Android does not expose this to native code). |
| Route reporting | **Build (thin)** | `Connection::paths()` / `path_events()`: selected path `is_ip()` → Direct, `is_relay()` → Relayed. Same-network vs internet is only shown in Transfer details (private vs public remote IP). |
| Verified streaming | **Build** (D5) | §5. Considered: iroh-blobs 0.105 (rejected, D5), `bao-tree` 0.17 (iroh-blobs' tree crate, pre-1.0 and released on the iroh-blobs train; source not read — rejected because `blake3::hazmat` already gives the two operations we need, CV per leaf and merge, with no extra dependency), own tree with `blake3::hazmat` (chosen). |
| Resume, compression, held route, cancel, delivery | **Build** | §4–§7. |
| Transport tuning | **As-is + config** | `Builder::transport_config(QuicTransportConfig)`: raise `stream_receive_window` / `receive_window` for high bandwidth-delay links; task 5/19 tunes with numbers. |

Feature notes: `portmapper` stays on (UPnP/NAT-PMP/PCP improve direct rates at home). `fast-apple-datapath` stays on for macOS (direct distribution); it calls private `sendmsg_x`/`recvmsg_x`, so turn it off before any App Store build (risk R6). `metrics` is off.

## 3. Identity and keys

### 3.1 Why a separate transport key

- iroh's identity is `SecretKey(ed25519_dalek::SigningKey)`, an in-process Ed25519 key, used by rustls for every handshake (`tls/resolver.rs` offers only `SignatureScheme::ED25519`). There is no hook for an external signer.
- Secure Enclave keys are P-256 only; Android Keystore hardware keys used here are P-256 (StrongBox supports P-256; minSdk 24).
- The device key is unlock-gated; QUIC handshakes, relay connects, and held downloads happen in the background.

So (as SPEC §5 anticipated) the device key certifies software keys.

### 3.2 Keys and certificate

| Key | Algorithm | Storage | Used for |
|---|---|---|---|
| Device key | ECDSA P-256 | Secure hardware, non-exportable, unlock-gated (macOS fallback per SPEC §5) | Registration proof, signing `DeviceCert`, rotation proof |
| Transport key | Ed25519 | Software; private key encrypted at rest with a hardware-bound wrapping key that does **not** require user presence (Android Keystore AES-GCM key; macOS Keychain item `…AfterFirstUnlockThisDeviceOnly`) | iroh endpoint id; server login; signing held-file headers |
| Hold key | X25519 | Same as transport key | HPKE recipient key for held files |

`DeviceCert` (`synk_proto::identity`) = `{version, device_key (65-byte SEC1 uncompressed), transport_key, hold_key, generation, issued_at, signature}`; the signature is DER ECDSA-SHA256 over `DeviceCert::signing_bytes()`:

```
"synk/device-cert/v1\0" || version u16 || device_key[65] || transport_key[32] || hold_key[32] || generation u32 || issued_at i64   (big-endian)
```

All signed messages use fixed layouts with their own NUL-terminated domain tag (`synk/register/v1`, `synk/rotate/v1`, `synk/login/v1`, `synk/hold/v1/signature`), never a serde encoding. Verification of P-256 signatures uses `ring` (`ECDSA_P256_SHA256_ASN1`, uncompressed SEC1 keys — the reason for the 65-byte encoding); Ed25519 uses `ed25519-dalek` (already in the tree via iroh).

### 3.3 Server, pinning, login, rotation

- **Registration** (device key, one unlock): `POST /v1/register/challenge {username, device_key}` → `{challenge_id, nonce}`; `POST /v1/register {challenge_id, username, cert, proof}` where `proof` signs `"synk/register/v1\0" || nonce || len || username || cert.signing_bytes()`. The device signs twice (proof and cert); task 14 should use one unlock for both (Android: timeout-based auth for a few seconds, or two `CryptoObject` prompts; macOS: `LAContext` reuse).
- **Server stores** per device: username, device key, current transport key (unique), hold key, cert bytes, cert generation (proposed columns, P3).
- **Login** (transport key, no prompt): `POST /v1/login/challenge {transport_key}` → nonce; `POST /v1/login {challenge_id, transport_key, signature}` over `"synk/login/v1\0" || nonce || transport_key`. Server checks the key is the current certified key of a registered device; returns a session token (suggest 12 h). App lock (native unlock on open) is unchanged and separate.
- **Contacts pin the device key** (from the contact list or invite preview, at connection time). A transport or hold key is accepted only through a `DeviceCert` that verifies under the pinned device key, with `generation` ≥ the highest seen. A different device key for the same username → blocked with the key-change warning (SPEC §5).
- **Rotation** (new transport/hold key, same device key): `POST /v1/certs/challenge` → nonce; `POST /v1/certs {challenge_id, cert (generation+1), proof}` signed with the device key. Server broadcasts `ContactCertRotated`. Peers also learn the new cert from `Hello`.
- **Reinstall / device-key reset**: the app's hardware key is gone, so the transport and hold keys (wrapped by app-scoped keys and stored in app data) are deleted with it and are useless anyway: no contact will accept a cert under a new device key without the key-change flow. The user registers again (SPEC: no recovery). Rule for task 14: generate transport and hold keys *after* the device key, and delete them whenever the device key is regenerated or reported permanently invalidated.

## 4. Peer protocol

### 4.1 Connection and streams

- One QUIC connection per pair of devices, ALPN `synk/1` (the major version; a breaking change adds `synk/2` and endpoints accept both for a while). Either side may dial; both directions of transfer share the connection.
- **Control stream**: the first bidirectional stream, opened by the dialer, which writes `Hello` first. Frames: `u32 BE length || CBOR ControlMessage`, max 4 MiB (§9).
- **Lanes**: further bidirectional streams opened by the **receiver** of a transfer. The receiver writes `LaneRequest` frames (same framing); the sender answers each request, in order, with binary frames: a 24-byte `FrameHeader` followed by `wire_len` bytes. Requests may be pipelined on a lane (spike used depth 2). Lanes end with `finish()`.
- Close codes: 0 normal, 1 not a contact, 2 no common protocol version, 3 bad `Hello`.

### 4.2 Session opening (`Hello`)

Each side sends `Hello {protocol_version, min_protocol_version, cert, app_version, features}` and verifies the peer's before anything else:

1. `negotiate_version(peer.protocol_version, peer.min_protocol_version)` is `Some` (else `Error{ProtocolVersion}`, close 2).
2. `cert` verifies (§3.2), `cert.device_key` is the pinned key of a connected contact, and `cert.transport_key == connection.remote_id()` (else `Error{BadCertificate}`, close 3; UI: Failed + warning).
3. `cert.generation` ≥ highest seen for that device key; store the newer cert.

Then: the sender re-sends `Offer` for every unaccepted outgoing transfer to this peer; the receiver sends `Resume` for every accepted, unfinished incoming transfer from this peer; both re-send unacknowledged `Delivered` and `Cancel`.

### 4.3 Messages

Types and field docs: `crates/synk-proto/src/peer.rs`. Summary (direction S = sender of the files, R = receiver):

| Message | Dir | Fields | Purpose |
|---|---|---|---|
| `Hello` | both | protocol_version, min_protocol_version, cert, app_version, features | §4.2 |
| `Offer` | S→R | transfer_id, sent_at, files[{name, size, root, leaf_log2, modified_at?}], note? (≤ 500 chars, ≤ 2000 bytes) | New send; re-sent idempotently after reconnect. ≤ 10,000 files. |
| `Accept` | R→S | transfer_id | R will pull now |
| `Defer` | R→S | transfer_id, reason (waiting_for_wifi, low_storage) | Accepted, not started (S shows Paused) |
| `Decline` | R→S | transfer_id, code | Refused (S shows Failed) |
| `Resume` | R→S | transfer_id, files[{file_index, root, verified (index ranges), saved}] | After any reconnect: what R has durably verified |
| `ResumeAck` | S→R | transfer_id, error?, unavailable[] | Continue, or why not; `unavailable` = files S can no longer read |
| `Progress` | R→S | transfer_id, files[FileProgress] | After each durable checkpoint, ≤ 2/s |
| `Delivered` | R→S | transfer_id, files[] | Files verified against root and saved |
| `DeliveredAck` | S→R | transfer_id, files[] | R may delete resume state |
| `Cancel` | both | transfer_id, reason (user, failed), code? | Stop; delete partial data and state |
| `CancelAck` | both | transfer_id | Tombstone may be dropped |
| `Error` | both | transfer_id?, code, detail | Request failed |
| `LaneRequest::Leaves` | R→S lane | transfer_id, items[{file_index, start, end}] (≤ 1024), zstd | Send these leaves (items may span files) |
| `LaneRequest::Manifest` | R→S lane | transfer_id, file_index, start, end (≤ 65,536 CVs) | Send these CVs |
| `FrameHeader` | S→R lane | kind (1 leaf, 2 manifest, 3 error), encoding (0 raw, 1 zstd), reserved u16, file_index u32, index u64, raw_len u32, wire_len u32 | Precedes each payload |

### 4.4 Flows

**Send, both online.** S hashes each file (root + manifest), persists the offer (§6), dials R, `Hello`s, sends `Offer`. R validates (sizes, names, free space, leaf_log2 supported), persists the accepted offer, replies `Accept`, opens lanes. Per file R first requests the manifest (files with ≥ 2 leaves), verifies it against the root, persists it, then requests missing leaves, verifies each on arrival, writes it into `<name>.synkpart`, and checkpoints (§6). When all leaves of a file are verified R re-hashes the file leaf by leaf from disk, checks the root, renames to the final name (Saved), and sends `Delivered`. S marks Delivered and replies `DeliveredAck`.

**Interruption.** Connection loss → both Paused. Reconnect with backoff while presence says the peer is online; after `Hello`, R sends `Resume` and pulls only `missing(verified)`. S answers `ResumeAck{error: UnknownTransfer|Cancelled}` if it cannot continue, or lists `unavailable` files (changed or unreadable; those become Failed on both sides).

**Cancel.** Either side: write a `cancelled` tombstone to its state, delete `.synkpart`/resume state (S also `DELETE /v1/holds/{id}` for any hold), send `Cancel`; the other side does the same and replies `CancelAck`; the tombstone is dropped then (it is re-sent after reconnects until acknowledged).

**Route changes.**

| From → To | Trigger | What happens |
|---|---|---|
| Relayed ↔ Direct | iroh path selection | Same connection and streams; engine only updates the route shown. |
| Direct/Relayed → Held | Connection lost and R offline (presence `ContactOffline`, or no reconnect within 30 s) | S creates a hold per undelivered file and uploads segments (§7). UI: Sending with route Held, then "Held · N h left" once complete. |
| Held → Direct/Relayed | R comes online (`ContactOnline`) while S still has the transfer | S dials, sends `Offer` (same `transfer_id`); R `Accept`s or `Resume`s and pulls direct. S pauses its upload. After delivery S deletes the hold. |
| Held download → Direct | S comes online while R is downloading from the hold store | R sends `Resume` with leaves verified so far (leaf indices are shared by both routes) and pulls the rest direct. |
| Direct → Held download | S goes offline after completing a hold | R downloads only missing segments from the server. |

### 4.5 Errors and UI states

`ErrorCode::disposition()` (in synk-proto) decides; the UI only sees the resulting file state (SPEC §7):

| Code | Disposition | Sender shows | Receiver shows |
|---|---|---|---|
| storage_full, source_unavailable, busy, internal, unknown | Pause | Paused (retries) | Paused (retries) |
| bad_certificate, not_contact | Block | Failed + key warning | Failed + key warning |
| protocol_version, bad_message, unsupported, unknown_transfer, cancelled, source_changed, too_large, verification_failed | Fail | Failed (Send again) | Failed |
| Local: OS stopped the app, network lost | – | Paused (SPEC invariant 8) | Paused |
| Local: hold expired (`HoldExpired` / `expired`) | – | Expired (Send again) | – |
| Local: hold quota exceeded (`quota_exceeded`) | – | Failed | – |
| Success | – | Sending → Delivered | Receiving → Saved |

`verification_failed`: R re-requests a leaf that fails verification up to 3 times, then cancels with this code. A cancelled transfer has no SPEC §7 state; how the UI shows it is an open question for synk-ui (P10).

## 5. Chunk scheme

- **Leaf**: `2^leaf_log2` bytes, v1 senders use 18 (256 KiB); the last leaf may be short; an empty file has 0 leaves. Receivers must accept 18 and may reject other values (10..=24 are describable) with `Unsupported`.
- **Tree**: every leaf is an aligned, complete subtree of the file's standard BLAKE3 tree. Leaf CV = `Hasher::new().set_input_offset(i << leaf_log2).update(leaf).finalize_non_root()`. Root = merge of CVs following BLAKE3's split rule (`hazmat::left_subtree_len`), finished with `merge_subtrees_root` — equal to `blake3::hash(file)` (unit-tested for 0 B, 1 B, chunk ± 1, leaf ± 1, k·leaf ± 1 for k up to 33, and the 256 KiB size). Files with one leaf: the leaf is checked against the root directly; manifest empty.
- **Manifest**: concatenated leaf CVs, 32 B per leaf (5 GB file: 19,074 leaves, 610,368 B). Fetched first via `LaneRequest::Manifest`, verified against the root before any leaf is accepted, persisted, then read from disk (32 B per leaf look-up), so memory stays flat.
- **Verification**: each leaf is checked against its CV as it arrives (any order, any lane); the whole file is checked against the root before rename (re-hash leaf by leaf from disk; a mismatching leaf found here is re-requested, not the whole file — this is how a partial file corrupted on disk is repaired, fault case 5).
- **Adaptive size vs fixed tree**: the tree never changes. What adapts is the *request size* (leaves per `LeafRequest`, 1..64 → 256 KiB..16 MiB) and the *lane count* (1..16), per transfer, from RTT, loss, and goodput (`PathStats`). Defaults: 4 lanes, 4 leaves per request, pipeline depth 2. Re-sent bytes after an interruption are bounded by the partially received leaves (≤ one per lane). If finer granularity is ever needed, a leaf's CV can be split into its children's CVs (the tree allows any power-of-two split), without changing the root.
- **Compression** (direct and relayed only): zstd per leaf, one zstd frame per payload, `encoding = 1`, `raw_len` = leaf length. S decides per file by compressing the first leaves; skip if the sample shrinks < 5% or the type is known-compressed; per leaf, send raw if zstd is not smaller. R requests with `zstd: true`, decompresses with an output bound of exactly `raw_len` (≤ leaf size) and rejects `wire_len` above the zstd bound for one leaf. Hashes are over raw bytes, so compression never affects verification or resume.
- **Small files**: one `Offer` carries up to 10,000 files; single-leaf files need no manifest round trip; a `LeafRequest` may list leaves from many files; `Delivered` batches file indices; resume state is per transfer, not per file.
- **Hold segments**: 16 leaves (4 MiB) per stored object (`HOLD_LEAVES_PER_SEGMENT`). 5 GB → 1,193 segments.

## 6. Resume state

Directory per transfer: `<app-data>/transfers/<transfer_id>/` (app-private). All state files are written with: write `<file>.tmp` → `fsync` → `rename` over `<file>` → `fsync` the directory. A state file never claims data that is not already durable.

**Receiver**

| File | Content | Written |
|---|---|---|
| `offer.cbor` | Accepted `Offer`, peer device key, save directory | Before sending `Accept` |
| `m<i>.cvs` | Manifest of file *i*, already verified against its root | Before the first leaf request for file *i* |
| `state.cbor` | Per file: `verified` and `reserved` index sets, `saved`; `delivered_acked`; `cancelled`; hold ids known; route | At each checkpoint |
| `<save-dir>/<name>.synkpart` | Leaf data at its offset | As leaves verify (no fsync per leaf) |

Checkpoint (every ~1 s or 32 MiB, and on pause/shutdown): `fdatasync` each touched `.synkpart` → write `state.cbor` with the newly verified leaves → **then** emit the progress event and `Progress` message (SPEC invariant 3).

Reservation: before R requests a leaf, the leaf must be inside the persisted `reserved` set; R reserves in windows of ≥ 32 MiB, so this costs one extra state write per window. **Recovery after a kill or reboot**: load state; for leaves in `reserved \ verified`, read them from `.synkpart` and verify against the manifest — matches become verified with no network traffic, others are requested again. Leaves outside `reserved` were never requested, so they are never read. Unverified bytes on disk are never trusted (SPEC invariant 2 / skill rule), and bytes re-sent after a kill are limited to leaves that were genuinely in flight.

**Sender**

| File | Content | Written |
|---|---|---|
| `offer.cbor` | The `Offer` and receiver device key | Before sending `Offer` |
| `source.cbor` | Per file: platform reference (path; macOS security-scoped bookmark; Android persisted content URI), size and mtime at offer time | With `offer.cbor` |
| `m<i>.cvs` | Manifest of file *i* | Before sending `Offer` |
| `state.cbor` | Per file: accepted/deferred/delivered/cancelled; last `Progress`; hold: `hold_id`, HPKE `enc`, content key, uploaded segment set, header uploaded, expiry | Before reporting progress or route changes |

S re-checks every leaf it reads against its own manifest before sending or encrypting it; a mismatch means the file changed → `SourceChanged` (this also guarantees an encrypted leaf is never produced twice from different plaintext under the same nonce, §7). Cancel and delivery remove the directory after the acknowledgement.

## 7. Held-file route

### 7.1 Construction

Per held file (one hold per file of a send):

1. S calls `POST /v1/holds {receiver_device_key, size, leaf_log2, header_len}` → `hold_id` (quota checked here).
2. HPKE base mode (RFC 9180), suite DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305, recipient = R's certified `hold_key`, `info = "synk/hold/v1/info\0" || transfer_id || file_index u32 || sender device key || receiver device key`. Gives `enc` and a context.
3. Header: `HeldHeader {version, transfer_id, file_index, file_count, file (name, size, root, leaf_log2), note?, sent_at, manifest}` → CBOR → `pad_header` (u32 length + zeros to a 4 KiB multiple, hiding name and note length) → `ctx.seal(aad = "synk/hold/v1/header")`.
4. `content_key = ctx.export("synk/hold/v1/content-key", 32)`.
5. Leaf *i*: `ChaCha20-Poly1305(content_key, nonce = 0u32 || i u64, aad = "synk/hold/v1/leaf\0" || i u64 || leaf_len u32 || is_last u8)`. Segment *s* = the 16 sealed leaves concatenated (each `leaf_len + 16` bytes). Uncompressed (D10), so the length of every segment is known in advance (`LeafLayout::held_segment_len`).
6. Envelope `HeldHeaderEnvelope {version, enc, sealed, sender_transport_key, signature}`; `signature` = Ed25519 by S's transport key over `"synk/hold/v1/signature\0" || hold_id || receiver device key || BLAKE3(enc || sealed)`.

Properties: confidentiality and integrity against the server (it never has the hold private key); sender authenticity via the signature checked against the sender's cert under the pinned device key (HPKE base mode alone does not authenticate the sender); leaves cannot be reordered, swapped between files, truncated, or extended (nonce/AAD bind index, length, last flag; distinct HPKE context per file); deterministic re-encryption after a crash because S persists `enc` and `content_key` and re-checks each leaf against its manifest before sealing (same plaintext, same nonce, same ciphertext — never a nonce reused with different plaintext). Replay of an old hold to R is detected by `transfer_id` (already delivered).

Crates (D10): `hpke` 0.15.1 with `default-features = false, features = ["x25519", "chacha", "alloc", "getrandom"]` (pure Rust over RustCrypto `x25519-dalek`, `chacha20poly1305`, `hkdf`, `sha2`; no paid audit — Cloudflare reviewed 0.8); `chacha20poly1305` 0.11.0 (NCC Group audit). Alternative if the security review prefers formally verified primitives: `hpke-rs` 0.8.0 + `hpke-rs-libcrux` (MPL-2.0). Both implement the same RFC 9180 wire format, so switching does not change this protocol. Task 10 must pass the RFC 9180 test vectors for the chosen suite and get a `security-reviewer` pass (device-identity skill rule for new constructions).

### 7.2 What the server sees

Sender and receiver device keys, plaintext size (exact, from `size`), leaf size, segment count and per-segment ciphertext lengths (all derivable from size), timestamps, IPs. Not: file name, note, root hash, manifest, transfer id, number of files in the send (each file is a separate hold; uploads of one send are linkable by timing only), content.

### 7.3 Upload and download (engine ↔ server)

| Step | Request | Notes |
|---|---|---|
| Create | `POST /v1/holds` `CreateHoldRequest` → `HoldStatus` | 403 if R is not S's connected contact; `quota_exceeded` against 5 GB/file, 20 GB/sender (config) |
| Header | `PUT /v1/holds/{id}/header` (octet-stream, CBOR envelope, ≤ 8 MiB, length = `header_len`) | Idempotent |
| Segment | `PUT /v1/holds/{id}/chunks/{s}` (octet-stream) | Body length must equal `held_segment_len(s)`; idempotent; any order; resumable per segment |
| Status | `GET /v1/holds/{id}` → `HoldStatus{uploaded, header_uploaded, state, expires_at}` | S resumes by uploading `missing(uploaded)` |
| Complete | `POST /v1/holds/{id}/complete` | Requires header + all segments; sets `completed_at`, `expires_at = +24 h`; pushes `HoldReady` to R (event + FCM) |
| List | `GET /v1/holds?role=receiver` / `?role=sender` | R finds held files on reconnect; S learns delivered/expired |
| Header | `GET /v1/holds/{id}/header` | R verifies signature, opens HPKE, checks manifest vs root |
| Segment | `GET /v1/holds/{id}/chunks/{s}` (supports `Range` at sealed-leaf boundaries) | R verifies AEAD, then leaf CV; checkpoints like the direct route |
| Delivered | `POST /v1/holds/{id}/delivered` | R, after whole-file root check and rename; server deletes objects immediately, keeps a tombstone, sends `HoldDelivered` to S |
| Cancel | `DELETE /v1/holds/{id}` | S; objects deleted |

Expiry is enforced by the server's sweeper and on every read (`expired` error, never served). Incomplete uploads idle for 24 h are dropped. S shows "Held · N h left" from `expires_at`; on `HoldExpired` S shows Expired with Send again.

## 8. Server API

### 8.1 Transport

HTTPS (TLS 1.3, axum) with JSON bodies, `application/octet-stream` for held objects, header `synk-protocol: 1`, `Authorization: Bearer <session>` on everything except the challenge/register/login calls. Server events over a WebSocket at `/v1/events` (JSON text frames, `ServerEvent`, tagged by `type`; unknown types decode as `unknown`). Byte values are unpadded base64url strings; times are Unix seconds. Secrets (invite tokens, push tokens) only in bodies, never in paths or query strings.

Considered and rejected for v1: running the API over iroh/QUIC (free mutual authentication by transport key, no tokens), because UDP is sometimes blocked exactly when the hold store is the only route, and HTTP tooling (curl, reverse proxy, rate-limit middleware) is simpler to operate. It can be added later as a second transport for the same types.

### 8.2 Endpoints

Paths are constants in `synk_proto::api::paths`; types in `synk_proto::api`.

| Area | Method + path | Request → Response | Auth | Task |
|---|---|---|---|---|
| Registry | `POST /v1/register/challenge` | `RegisterChallengeRequest` → `ChallengeResponse` | none, rate-limited by IP | 6 |
| | `POST /v1/register` | `RegisterRequest` → `SessionResponse` | proof (device key) | 6 |
| Login | `POST /v1/login/challenge` | `LoginChallengeRequest` → `ChallengeResponse` | none | 6 |
| | `POST /v1/login` | `LoginRequest` → `SessionResponse` | signature (transport key) | 6 |
| Certs | `POST /v1/certs/challenge` | – → `ChallengeResponse` | session | 6 |
| | `POST /v1/certs` | `RotateCertRequest` → 204 | session + proof (device key) | 6 |
| Contacts | `GET /v1/contacts` | – → `ContactList` | session | 7 |
| | `POST /v1/contacts` | `AddContactRequest` → `AddContactResponse` | session | 7 |
| | `POST /v1/contacts/remove` | `RemoveContactRequest` → 204 (connected: both edges; waiting: withdraw) | session | 7 |
| Invites | `POST /v1/invites` | – → `CreateInviteResponse` | session | 7 |
| | `GET /v1/invites` | – → `InviteList` | session | 7 |
| | `DELETE /v1/invites/{invite_id}` | – → 204 | session | 7 |
| | `POST /v1/invites/preview` | `InviteTokenRequest` → `InvitePreview` | session | 7 |
| | `POST /v1/invites/accept` | `InviteTokenRequest` → `AcceptInviteResponse` | session | 7 |
| Presence | `PUT /v1/presence` | `PublishPresenceRequest` → 204 | session | 8 |
| | `GET /v1/presence/{device_key}` | – → `PresenceResponse` (404 for non-contacts) | session | 8 |
| Events | `GET /v1/events` (WebSocket) | server → `ServerEvent` | session | 8 |
| Relay | `GET /relay` on the relay host (WebSocket, iroh relay protocol), QAD UDP 7842 | iroh-relay | endpoint id ∈ registered transport keys | 8 |
| Hold | §7.3 | | session | 9 |
| Push | `PUT /v1/push-token` / `DELETE /v1/push-token` | `PushTokenRequest` → 204 | session | 18 |
| Errors | any non-2xx | `ApiError {code, message, retry_after_secs?}` | – | all |

Behaviour notes for the server tasks:

- **Challenges**: single use, ~60 s expiry, bound to purpose and subject (username + device key, transport key, or session). A replayed or reused nonce fails with `unauthorized`.
- **Contacts**: `POST /v1/contacts` returns `waiting` whether or not the username exists unless it completes a mutual pair (enumeration resistance, plus rate limits per device and IP). `ContactList` returns connected `Contact`s (with device key and cert) and `WaitingAdd`s (username only — no key, so a waiting entry reveals nothing). Invite accept connects both sides in one transaction; tokens are 256-bit, stored hashed, single use, 7-day expiry, cancellable.
- **Presence**: a device is *online* while its endpoint is connected to the relay (`AccessControl::on_connect`/`on_disconnect`, same process). `PUT /v1/presence` stores the last `PeerAddr`; `ContactOnline{addr}` goes to connected contacts only.
- **Relay access**: `on_connect` admits `request.endpoint_id()` if it is the current transport key of a registered, non-released device; otherwise `Access::Deny{reason}` (clients see it via `RelayStatus::auth_denied_reason`). Per-client rate limits via `Limits.client_rx`.
- **Suggested rate limits** (config): register challenge 5/min/IP; login 10/min/transport key; contact add 20/h and 100/day per device; invite preview/accept 10/min/device and 30/h/IP; presence GET 60/min/device; hold create 30/h/device.
- **Logs**: never keys, tokens, signatures, nonces, chunk bytes; usernames at debug only.

## 9. Wire encoding

- **Peer control and lane requests**: `u32 BE length || CBOR` (RFC 8949, `ciborium`). Length checked against `MAX_CONTROL_FRAME` (4 MiB) before allocating. Messages are adjacently tagged `{"type": "<snake_case>", "body": {…}}`.
- **Lane responses**: `FrameHeader` (24 bytes, big-endian: kind u8, encoding u8, reserved u16 = 0, file_index u32, index u64, raw_len u32, wire_len u32) + payload. Receivers validate kind, encoding, reserved bits, index, and lengths against the layout before reading the payload.
- **Server API**: JSON (`serde_json`), same serde derives.
- **Bytes**: fixed-size newtypes (`Hash`, keys, ids) and `ByteBuf` serialise as CBOR byte strings in binary formats and as unpadded base64url strings in JSON (`is_human_readable`).
- **Compatibility rules** (transfer-engine skill: adding a field must stay backward compatible): new optional fields get `#[serde(default)]`; decoders ignore unknown fields; unknown enum values decode as `Unknown`/`Other` where declared; an unknown message type decodes as `DecodeError::UnknownType`, answered with `Error{Unsupported}` and otherwise ignored. A new message type or changed meaning bumps `PROTOCOL_VERSION`; peers use the highest common version (`negotiate_version`). Breaking changes get a new ALPN.
- **Why not postcard** (the iroh ecosystem default): it is not self-describing, so adding a struct field breaks every older decoder.

## 10. Spike

Code: `crates/synk-core/src/net/spike.rs` (all iroh use), `crates/synk-core/src/tree.rs` (BLAKE3 leaf tree, kept for task 3), CLI commands in `crates/synk-cli/src/main.rs`. Marked SPIKE; task 3 replaces the transfer code.

What it does: two processes on one machine. `spike-recv` binds an iroh endpoint (`presets::Minimal`, relay disabled, no address lookup), prints a ticket `<endpoint id>@<ip:port,…>`, accepts one connection, reads `Offer` on the control stream (synk-proto CBOR frames), replies `Accept`, fetches and verifies the manifest on a lane, then pulls 256 KiB leaves on 4 parallel lanes (depth-2 pipelining), verifies each leaf against its CV, writes into `<name>.synkpart`, re-hashes the whole file against the root, renames, sends `Delivered`, waits for `DeliveredAck`. `spike-send` hashes the file, dials the ticket, offers, and serves lanes, re-verifying every leaf it reads.

Reproduce:

```sh
cargo build --release -p synk-cli
target/release/synk-cli spike-recv --out /tmp/synk-out --ticket-file /tmp/synk-ticket   # terminal 1
target/release/synk-cli spike-send --ticket-file /tmp/synk-ticket <file>                # terminal 2

# Self-hosted relay with access control (in-process relay from iroh's test utilities):
cargo build --release -p synk-cli --features spike-relay
target/release/synk-cli spike-recv --out OUT --ticket-file T --relay ALLOW [--relay-only]
target/release/synk-cli spike-send --ticket-file T [--register ALLOW] <file>
```

Results on the owner's Mac (macOS 27.0, arm64), single runs, one machine — evidence that the design works, **not** speed claims:

| Case | Result |
|---|---|
| 0 B, 1 B, 262,144 B (1 leaf), 262,145 B (2 leaves) | Byte-identical (SHA-256 of input and output equal), root verified, no `.synkpart` left |
| 200 MiB random (800 leaves), direct | Byte-identical in both runs (2.41 s and 1.52 s with 4 lanes); selected path `direct` (LAN IP) |
| Relay A: receiver `--relay-only`, sender registered, 50 MiB | Byte-identical; only path `relay` (self-hosted, access-controlled) |
| Relay B: sender not registered | Refused: `relay refused this endpoint: https://127.0.0.1:…/: denied (not a registered device)` |
| Relay C: receiver with relay + IP, sender dials by id + relay URL only | Byte-identical; the connection had both a `relay` path and a `direct` path, `direct` selected at the end. The sender knew no IP address, so the direct path came from hole punching on the live connection |
| Android cross-builds with NDK 28.2 clang (API 24): `synk_ffi` for aarch64, armv7, x86_64; `synk-cli` for aarch64 (links the spike's iroh code into a PIE executable) | All build; ring, noq, netwatch, portmapper, iroh compile and link for Android. Not run on a device. |

## 11. Risks

| # | Risk | Mitigation / owner |
|---|---|---|
| R1 | iroh 1.x and its QUIC fork `noq` are young (multipath, NAT traversal rewritten); behaviour under loss and network switches is unproven for us. | Exact pin; everything behind `synk-core::net`; network-testing profiles in tasks 11/19 before trusting it. |
| R2 | `hpke` crate has no paid audit. | RFC 9180 test vectors in task 10; security-reviewer pass; drop-in alternative `hpke-rs` + libcrux. |
| R3 | Android scoped storage: a Rust process cannot freely create files in `Download/Synk`; `.synkpart` likely lives in app-specific storage and the finished file is published through MediaStore, which is a copy for 5 GB (time, double space) unless the platform allows a move. | Task 17 decides; may need SPEC invariant 4 wording (P8). |
| R4 | Sender must re-open the source after a kill or reboot: Android needs persisted SAF URI permissions; sandboxed macOS needs security-scoped bookmarks. Otherwise resume after reboot fails on the sender. | `source.cbor` stores a platform reference; tasks 12/17. |
| R5 | Biometric-enrolment change invalidates the device key by default (device-identity skill), which under "no recovery" means a new identity and a key-change warning for every contact. | Task 14 to weigh `setInvalidatedByBiometricEnrollment(false)` / Secure Enclave `.userPresence` vs `.biometryCurrentSet`; owner decision. |
| R6 | `fast-apple-datapath` resolves private `sendmsg_x`/`recvmsg_x` at runtime. | Fine for direct macOS distribution; disable for any App Store/iOS build. |
| R7 | Relay runs in the server process: a relay bug or overload affects the API. | Separate listener/ports; `Limits.client_rx`; can be split into its own process later without protocol changes. |
| R8 | iroh-relay `server` feature pulls ACME, rcgen, clap, toml into the server binary. | Server only; acceptable. TLS can be terminated by the relay itself or by the reverse proxy (relay then runs plain HTTP; WebSocket upgrade must pass through). Task 20. |
| R9 | Presence = relay connection; a killed Android app is offline until FCM wakes it, so most phone-bound sends start as Held. | Expected by SPEC flow 4; switch to direct when the phone comes online. |
| R10 | Header manifest grows with file size (≈ 600 KiB per 5 GB) and is sealed as one HPKE message. | Bounded by `MAX_HEADER_LEN` (8 MiB) — enough for ~65 GB files; quotas are lower. |
| R11 | Held route without compression costs upload time for compressible files. | Measure in task 19; option: compress before encrypting with size padding (needs a SPEC/security decision). |
| R12 | Pinning trusts the server at first contact: a server that lies about a device key when two people connect could sit in the middle from then on. | Inherent in SPEC §5 (pin at connection time). A device-key fingerprint that people can compare out of band would close it; whether the "code" on the You screen (SPEC §7) is meant for that is an owner/UI decision. |

## 12. Proposed SPEC changes

Not applied; for the owner and orchestrator.

| # | Section | Proposal | Why |
|---|---|---|---|
| P1 | §5 Login; device-identity skill "Login" | Login challenge is signed by the **certified transport key**; the hardware device key signs registration and certificate rotation. | Background relay connects, FCM-woken held downloads, and reconnects cannot show an unlock prompt. App lock stays as is. |
| P2 | §5 Transport key; §5 Encryption "Held files" | The device key certifies **two** software keys (Ed25519 transport, X25519 hold) in one `DeviceCert`; held files are encrypted for the receiver's certified **hold key**. | Secure Enclave and Keystore keys are P-256 and unlock-gated; Keystore ECDH needs API 31 (minSdk is 24); decryption must work in the background. |
| P3 | §6 Data model | `devices` + `transport_key` (unique), `hold_key`, `cert`, `cert_generation`; new `sessions(token_hash, device_key, expires_at)` and `challenges(id, nonce, purpose, subject, expires_at, used_at)`; `invites` + `id`, `created_at`; `held_files` + `leaf_log2`, `header_len`, `header_uploaded`, `created_at`, `last_activity_at`, `cancelled_at`, and `uploaded_chunks` as a set (not a count). | Needed by §3.3, §7.3, §8. |
| P4 | §6 Hold store; synk-server skill "using the same chunk hashes as the engine" | "Using the same chunk *indices* (leaves grouped into 4 MiB segments) as the engine"; the server never receives plaintext chunk hashes. | Plaintext hashes would let the server confirm known content. Integrity comes from exact lengths at upload and AEAD + leaf CVs at the receiver. |
| P5 | §4 invariant 6 (compression) | Compression applies to direct and relayed transfers; held data is stored uncompressed in v1. | Exact sizes for quota checks before the first chunk; no compressibility side channel to the server. Revisit with numbers (R11). |
| P6 | §4 invariant 7 | "Stream count and *request* size adapt…; the 256 KiB verification leaf is fixed per file." | Clarifies how adaptation coexists with a fixed hash tree. |
| P7 | §6 Presence | Define "reachable" as "connected to the Synk relay". | Precise and free (relay access hooks). |
| P8 | §4 invariant 4 | Allow "renamed or published (Android MediaStore)" after full verification, if task 17 confirms rename into Downloads is impossible. | R3. |
| P9 | §4 Routes "Direct, same network" | Works whenever both devices reach the server (brokered LAN addresses); server-less LAN discovery (mDNS) is out of v1. | mDNS broadcasts the endpoint id on every LAN and needs Android multicast permissions. |
| P10 | §7 file states | Decide how a cancelled send appears (no state today). | Engine emits a terminal `Cancelled`; UI wording is not an engine decision. |
| P11 | CLAUDE.md / SPEC §3 "iroh is used only inside synk-core::net" | Add one exception: the server's relay module (e.g. `server/src/relay.rs`) imports `iroh-relay`. | The relay must run in the server (SPEC §6); alternatively wrap it in a `synk-core::net` feature, which drags the engine into the server. |
| P12 | §11 | Record iroh 1.4.1 / iroh-relay 1.4.1, the crates in §1, and the spike findings (done in this task). | – |
