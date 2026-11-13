# Synk protocol

Version 1 (`synk_proto::PROTOCOL_VERSION = 1`, ALPN `synk/1`). Written by task 2 on 2026-11-13 from the sources listed in §1 and proved by the spike in §10; §4 (reconnect, resume, delivery, pause, cancel) and §6 were completed by task 4 from the implementation and its fault-injection tests. The Rust types for everything below are in `crates/synk-proto`; where this document and the crate disagree, fix one of them in the same change.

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
| Addressing / discovery | **Build (thin)** | Not an iroh `AddressLookup` (task 22 decision: the engine dials with an explicit `EndpointAddr` built from a `PeerAddr`, so no lookup service is registered in iroh). The engine's `AddressBook` is `synk_core::link::ServerDirectory`: the presence cache (event stream's `PresenceSnapshot`, `ContactOnline`/`ContactOffline`), falling back to `GET /v1/presence/{device_key}` while the stream is down; looked up before every dial. Publishing: `PUT /v1/presence` with the endpoint's address after every relay (re)connect, every address change, and every event-stream reconnect (§8.3). No `PkarrPublisher`, `PkarrResolver`, or `DnsAddressLookup`. |
| Who may connect | **Build (thin)** | `EndpointHooks`: `before_connect` allows only contacts' transport keys; `after_handshake` rejects any remote id that is not a current contact transport key (close code 1). Both ask `ContactPolicy::check_transport`: the certified transport key of a connected, unblocked contact, or the key the live presence reports for such a contact (a rotation not yet seen as an event); an unknown key re-reads the contact list first (at most every 5 s, waiting at most 5 s), so a contact that just rotated is not refused. Then `Hello` binds the id to the pinned device key (§4.2). Before dialling, the engine asks `ContactPolicy::peer_status`: a removed contact ends its transfers `Failed(not_contact)`, a blocked one (key change) `Failed(bad_certificate)`. |
| LAN discovery | **Off in v1** | Brokered addresses include LAN IPs, so two devices on one Wi-Fi go direct as long as both reach the server. `iroh-mdns-address-lookup` 0.6.1 could add server-less LAN discovery later; it broadcasts the endpoint id to everyone on the LAN and needs a multicast lock on Android, so it is not in v1 (see P9). |
| Network changes | **As-is + hook** | iroh detects changes on macOS; Android must call `Endpoint::network_change()` from the platform connectivity callback (iroh docs say Android does not expose this to native code). |
| Route reporting | **Build (thin)** | `Connection::paths()` / `path_events()`: selected path `is_ip()` → Direct, `is_relay()` → Relayed. Same-network vs internet is only shown in Transfer details (private vs public remote IP). |
| Verified streaming | **Build** (D5) | §5. Considered: iroh-blobs 0.105 (rejected, D5), `bao-tree` 0.17 (iroh-blobs' tree crate, pre-1.0 and released on the iroh-blobs train; source not read — rejected because `blake3::hazmat` already gives the two operations we need, CV per leaf and merge, with no extra dependency), own tree with `blake3::hazmat` (chosen). |
| Resume, compression, held route, cancel, delivery | **Build** | §4–§7. |
| Transport tuning | **As-is + config** | `Builder::transport_config(QuicTransportConfig::builder()…)` from `net::TransportTuning` (`Tuning::transport`; task 5 defaults, task 19 tunes with numbers): keep-alive 2 s on the connection and each path, path idle 6 s, connection idle 8 s (noq never times out before 3 × PTO, so slow links keep their connection), `stream_receive_window` 2 MiB (one lane's pipeline of the largest default request), `receive_window` 16 MiB (twice the in-flight cap of a pull, and a bound on what a peer can make us buffer; noq's default is unlimited), `send_window` 16 MiB. The selected path's `PathStats` (rtt, bytes received, packets sent and lost) feed the adaptive policy (§5). |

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

All signed messages use fixed layouts with their own NUL-terminated domain tag (`synk/register/v1`, `synk/rotate/v1`, `synk/login/v1`, `synk/hold/v1/signature`), never a serde encoding. Verification (`synk_proto::verify`, feature `verify`) uses `ring` for both: P-256 with `ECDSA_P256_SHA256_ASN1` (uncompressed SEC1 keys — the reason for the 65-byte encoding) and Ed25519 with `ED25519`. The server verifies with it; iroh's own handshakes use `ed25519-dalek` internally.

### 3.3 Server, pinning, login, rotation

- **Registration** (device key, one unlock): `POST /v1/register/challenge {username, device_key}` → `{challenge_id, nonce}`; `POST /v1/register {challenge_id, username, cert, proof}` where `proof` signs `"synk/register/v1\0" || nonce || len || username || cert.signing_bytes()`. The device signs twice (proof and cert); task 14 should use one unlock for both (Android: timeout-based auth for a few seconds, or two `CryptoObject` prompts; macOS: `LAContext` reuse).
- **Server stores** per device (`server/migrations/0001_registry.sql`): username, device key, current transport key, hold key, cert (CBOR), cert generation, `created_at`, `last_login_at`, `released_at`. Uniqueness of username (case-insensitive), device key, and transport key applies to **active** (non-released) devices only, so a released username can be registered again. Times are stored as BIGINT Unix seconds. `register/challenge` already answers 409 `conflict` when the username or device key is taken by an active device, before the client signs anything (the insert still enforces it).
- **Challenge errors**: a challenge used after its expiry is consumed and answers 410 `expired`; an unknown, replayed, or already-used challenge answers 401 `unauthorized`; a challenge presented for the wrong purpose or subject also answers 401 and is **not** consumed.
- **Login** (transport key, no prompt): `POST /v1/login/challenge {transport_key}` → nonce; `POST /v1/login {challenge_id, transport_key, signature}` over `"synk/login/v1\0" || nonce || transport_key`. Server checks the key is the current certified key of a registered, non-released device; returns a session token (12 h default), stored as SHA-256 in `sessions(token_hash, device_id → devices.id, created_at, expires_at)`. App lock (native unlock on open) is unchanged and separate.
- **Contacts pin the device key** (from the contact list or invite preview, at connection time). A transport or hold key is accepted only through a `DeviceCert` that verifies under the pinned device key, with `generation` ≥ the highest seen. A different device key for the same username → blocked with the key-change warning (SPEC §5).
  - Client (task 22, `synk_core::link::directory`): pins are kept by username in `<link state dir>/contacts.cbor`. Every change (new pin, newer certificate, key-change block, removal, forget) is made on a copy, written durably (temp file, fsync, rename, directory fsync), and only then used by the contact policy, the address book, the contact list, or events, so a crash never loses a pin that was already relied on; a failed write changes nothing (a removal still cuts the contact off in memory). The file is loaded at start, so known contacts are accepted and dialled before the server answers. A certificate from the server (contact list, `ContactConnected`, `ContactCertRotated`, invite accept, mutual add) or from a verified `Hello` replaces the stored one only if its generation is higher; a lower one is ignored (rollback). A different device key for a pinned username marks the contact blocked (`KeyChanged` event, existing session closed, transfers `Failed(bad_certificate)`); it stays blocked until the person removes the contact, which forgets the pin. A contact the server removed (`ContactRemoved`, or missing from a full contact list) keeps its pin but is disconnected; reconnecting later under the same key restores it silently, under another key it is a key change (this covers a username released after 90 days and registered by someone else).
- **Rotation** (new transport/hold key, same device key): `POST /v1/certs/challenge` → nonce; `POST /v1/certs {challenge_id, cert (generation+1), proof}` signed with the device key; the new transport key must not belong to another active device (409). Existing sessions stay valid across a rotation. Server broadcasts `ContactCertRotated` (task 8). Peers also learn the new cert from `Hello`.
  - Client (task 22): the new keys and their signed certificate are stored as *pending* before `POST /v1/certs` is sent, and become current (old keys deleted) when it succeeds. If the answer is lost, the next login settles it: a login with the current key succeeding means the server never took the new certificate (pending dropped); a login refused for the current key and accepted for the pending one means it did (pending promoted). The iroh endpoint's identity is the transport key, so the engine restarts after a rotation (`LinkEvent::KeysRotated`).
- **Key store** (task 22, `synk_core::keystore`): one identity item (device key, transport and hold secrets, username, certificate, pending rotation) written atomically through a `SecretStore` (platform: encrypted at rest with a hardware-bound key that needs no user presence; `synk-cli`: files 0600), so registration and rotation are single atomic updates, and a cancelled unlock writes nothing. The session is a separate item. The device key signs through `DeviceSigner::sign(purpose, messages)`: asynchronous (an unlock prompt may take long or be cancelled) and batched (registration and rotation each sign the certificate and the proof after one unlock).
- **Reinstall / device-key reset**: the app's hardware key is gone, so the transport and hold keys (wrapped by app-scoped keys and stored in app data) are deleted with it and are useless anyway: no contact will accept a cert under a new device key without the key-change flow. The user registers again (SPEC: no recovery). Rule for task 14: generate transport and hold keys *after* the device key, and delete them whenever the device key is regenerated or reported permanently invalidated.

## 4. Peer protocol

### 4.1 Connection and streams

- One QUIC connection per pair of devices, ALPN `synk/1` (the major version; a breaking change adds `synk/2` and endpoints accept both for a while). Either side may dial; both directions of transfer share the connection. When a second verified connection to the same device appears there are two cases. (a) Its `Hello` carries another non-zero `instance` than the session already held: the peer process restarted, the old connection is dead (the peer cannot have sent a close), and the new connection replaces it at once. (b) Otherwise both dialled at once: both devices keep the one dialled by the device with the lower transport key (bytewise) and close the other with code 0. A device whose own dial completes after the peer's connection became a session closes its dialled connection (code 0) instead of finishing `Hello` on it, so a transfer already running on the peer's connection is not disturbed. A connection whose peer vanished without restarting is noticed by the transport within about 6–8 s (keep-alive 2 s, path idle 6 s, connection idle 8 s; §2 "Transport tuning").
- **Control stream**: the first bidirectional stream, opened by the dialer, which writes `Hello` first. Frames: `u32 BE length || CBOR ControlMessage`, max 4 MiB (§9).
- **Lanes**: further bidirectional streams opened by the **receiver** of a transfer. The receiver writes `LaneRequest` frames (same framing); the sender answers each request, in order, with binary frames: a 24-byte `FrameHeader` followed by `wire_len` bytes. Requests may be pipelined on a lane (depth 1..4, chosen by the receiver's policy, §5). Lanes end with `finish()`. A request for a transfer that is unknown, cancelled, or not offered to this peer, or one that breaks the limits (`MAX_ITEMS_PER_LEAF_REQUEST` items, `MAX_LEAVES_PER_LEAF_REQUEST` = 64 leaves, `MAX_CVS_PER_MANIFEST_REQUEST` CVs, ranges inside the file), is answered with one `Error` frame (`unknown_transfer` / `bad_message`) and the sender finishes the lane. A leaf the sender cannot serve is answered the same way (`source_changed` or `source_unavailable`).
- Close codes: 0 normal, 1 not a contact, 2 no common protocol version, 3 bad `Hello`.

### 4.2 Session opening (`Hello`)

Each side sends `Hello {protocol_version, min_protocol_version, cert, app_version, features, instance}` and verifies the peer's before anything else (`instance` is a random non-zero number chosen when the process starts; 0 or absent = not stated; see §4.1):

1. `negotiate_version(peer.protocol_version, peer.min_protocol_version)` is `Some` (else `Error{ProtocolVersion}`, close 2).
2. `cert` verifies (§3.2), `cert.device_key` is the pinned key of a connected contact, and `cert.transport_key == connection.remote_id()` (else `Error{BadCertificate}`, close 3; UI: Failed + warning).
3. `cert.generation` ≥ highest seen for that device key. The highest generation seen is kept in the transfer store (`peers/`, §6) and written before the session is used, so an older certificate stays refused after a restart. A newer certificate that passed these checks is handed to the contact policy (`ContactPolicy::cert_verified`), which keeps it with the pin: this is how a rotation reaches a device whose event stream missed `ContactCertRotated`.

Then, on every new session, in this order:

1. Both sides re-send `Cancel` for every cancellation the peer has not acknowledged (tombstones, §4.4), before anything else is read from the peer.
2. The sender re-sends `Offer` for every outgoing transfer to this peer that is not delivered (accepted or not, unless the user paused it). `Offer` is idempotent by `transfer_id`: the receiver answers a transfer it already knows with what it has (`Defer` again if it is deferred, `Resume` if it is accepted and has not stated it on this session yet, `Delivered` if everything is saved, `Cancel` if it cancelled) and a transfer it does not know like a new one. This is what brings a transfer back when one side lost its state.
3. The receiver sends `Resume` for every accepted, unfinished incoming transfer from this peer and waits for `ResumeAck` before it opens lanes (it asks again after 30 s without an answer). A transfer accepted on this very session needs no `Resume`: `Accept` is enough.
4. The receiver re-sends `Delivered` for saved files whose `DeliveredAck` is outstanding.

### 4.3 Messages

Types and field docs: `crates/synk-proto/src/peer.rs`. Summary (direction S = sender of the files, R = receiver):

| Message | Dir | Fields | Purpose |
|---|---|---|---|
| `Hello` | both | protocol_version, min_protocol_version, cert, app_version, features, instance | §4.2 |
| `Offer` | S→R | transfer_id, sent_at, files[{name, size, root, leaf_log2, modified_at?}], note? (≤ 500 chars, ≤ 2000 bytes) | New send; re-sent idempotently after reconnect. ≤ 10,000 files. |
| `Accept` | R→S | transfer_id | R will pull now |
| `Defer` | R→S | transfer_id, reason (waiting_for_wifi, low_storage) | Accepted, not started (S shows Paused) |
| `Decline` | R→S | transfer_id, code | Refused (S shows Failed) |
| `Resume` | R→S | transfer_id, files[{file_index, root, verified (index ranges), saved}] | After any reconnect, pause, or retry: what R has durably verified (all files of the offer) |
| `ResumeAck` | S→R | transfer_id, error?, unavailable[] | No error = continue; `unavailable` = files S can no longer send (changed or gone). Errors: `unknown_transfer`, `cancelled` (terminal), or a Pause code (`paused`, `source_unavailable`, `internal`: R asks again later) |
| `Progress` | R→S | transfer_id, files[FileProgress] | After each durable checkpoint, ≤ 2/s |
| `Delivered` | R→S | transfer_id, files[] | Files verified against root and saved. Re-sent after every reconnect until acknowledged |
| `DeliveredAck` | S→R | transfer_id, files[] | R may delete resume state. Also the answer to `Delivered` for a transfer S has already finished and forgotten |
| `Cancel` | both | transfer_id, reason (user, failed), code? | Stop; delete partial data and state |
| `CancelAck` | both | transfer_id | Tombstone may be dropped |
| `Error` | both | transfer_id?, code, detail | Request failed |
| `LaneRequest::Leaves` | R→S lane | transfer_id, items[{file_index, start, end}] (≤ 1024), zstd | Send these leaves (items may span files) |
| `LaneRequest::Manifest` | R→S lane | transfer_id, file_index, start, end (≤ 65,536 CVs) | Send these CVs |
| `FrameHeader` | S→R lane | kind (1 leaf, 2 manifest, 3 error), encoding (0 raw, 1 zstd), reserved u16, file_index u32, index u64, raw_len u32, wire_len u32 | Precedes each payload |

### 4.4 Flows

**Send, both online.** S hashes each file (root + manifest), persists the offer (§6), dials R, `Hello`s, sends `Offer`. R validates (sizes, names, free space, leaf_log2 supported), persists the accepted offer, replies `Accept`, opens lanes. Per file R first requests the manifest (files with ≥ 2 leaves), verifies it against the root, persists it, then requests missing leaves, verifies each on arrival, writes it into `<name>.synkpart`, and checkpoints (§6). When all leaves of a file are verified R re-hashes the file leaf by leaf from disk, checks the root, renames to the final name (Saved), and sends `Delivered`. S marks Delivered and replies `DeliveredAck`.

**Offer checks (receiver).** `Decline{bad_message}` for 0 or more than 10,000 files, or a `transfer_id` already used by another peer or by one of the receiver's own sends; `Decline{unsupported}` for `leaf_log2 ≠ 18`; `Decline{too_large}` for a size beyond `MAX_FILE_SIZE`. Then the accept policy decides (`Accept`, `Defer`, `Decline`); an accepted offer whose total size exceeds the free space of the save directory is answered `Defer{low_storage}` instead. Names are untrusted: the receiver replaces path separators, `:*?"<>|` and control characters with `_`, drops bidi-override characters, leading dots (no hidden files), trailing dots and spaces, prefixes reserved device names (`CON`, `NUL`, `COM1`, …) with `_`, appends `_` to names ending in `.synkpart`, shortens to 200 bytes keeping a short extension, uses `file` when nothing is left, and makes the name unique against files and partials on disk and the other files of the send (case-insensitively) as `name (n).ext`. The `.synkpart` is created exclusively when the offer is accepted, and the final rename never replaces an existing file (hard link + unlink, or check-then-rename on file systems without links).

**Failures.** Whoever *detects* a failure ends the transfer: the receiver on repeated verification failure or a protocol violation sends `Cancel{failed, code}`; the sender, when a leaf no longer matches its manifest, answers the lane with an `Error` frame and sends `Cancel{failed, source_changed}`. A side that learns of a failure from the peer (an `Error` frame, `Cancel`, or `Decline`) does not send `Cancel` back; it answers `Cancel` with `CancelAck`. A receiver that pauses on a local error with `Disposition::Pause` (for example `storage_full`) sends `Error{transfer_id, code}` so the sender shows Paused too. A `Cancel` for a transfer that is already gone is still answered with `CancelAck`.

**Interruption.** Connection loss → both Paused (never Failed). Each side that still needs the peer dials again with backoff (250 ms doubling to 30 s, ±20% jitter; an address is looked up before every attempt, so a peer that came back on another address is found; the platform layer can ask for an immediate attempt). After `Hello` the steps of §4.2 run. R first makes everything it received durable (a checkpoint, §6), then states it in `Resume` and, after `ResumeAck`, pulls only `missing(verified)`. S checks that every file still to be delivered is the offered file (§6 "Sender") before it answers:

| `ResumeAck` | R does |
|---|---|
| no error | marks the `unavailable` files Failed (their partial data is removed, the other files continue; the transfer ends Failed once those are saved) and pulls |
| `cancelled` | ends Cancelled by the peer |
| `unknown_transfer`, other Fail codes | ends Failed. Exception: if every file is saved by then, the question merely crossed the delivery; R goes on to confirm the delivery instead |
| `paused`, `source_unavailable`, `internal`, other Pause codes | stays Paused and sends `Resume` again after a delay (1 s doubling to 30 s), or at once when S offers the transfer again |

The same works when only one side restarted, when both did, and in either order: a restarted side loads its transfers before it accepts a connection, so a `Resume` or a repeated `Offer` always finds the transfer it is about. If S has no record of the transfer at all it answers `unknown_transfer`; if R has none, S's repeated `Offer` starts it again from nothing.

**Delivery.** R records a file as saved before it sends `Delivered`, and keeps the transfer until `DeliveredAck` covers every saved file; `Delivered` is sent again on every new session, when S offers the transfer again, and every 30 s while unanswered. S records the delivery durably before it answers `DeliveredAck`, then forgets the transfer; `Delivered` for a transfer S no longer knows is answered with `DeliveredAck` for the same files, so a lost acknowledgement never makes R download anything again.

**Pause (user).** Either side may pause a transfer; the flag is durable. A paused R stops pulling and sends `Error{transfer_id, paused}`; while paused it answers a repeated `Offer` the same way. A paused S answers lane requests with an `Error` frame (`paused`), `Resume` with `ResumeAck{paused}`, and sends `Error{transfer_id, paused}`; when resumed it sends `Offer` again, which R answers with `Resume`. The other side shows Paused and keeps its data.

**Cancel.** Either side: write a `cancelled` tombstone to its state (the `Cancel` to send: reason and code), delete `.synkpart` files (S also `DELETE /v1/holds/{id}` for any hold), send `Cancel`; the other side deletes its partial data and state and replies `CancelAck`; the tombstone and the rest of the transfer's directory are removed then. Until then the `Cancel` is sent again at the start of every new session (also after a restart: the tombstone is loaded from the store), a repeated `Offer` or `Resume` for the transfer is answered with `Cancel` / `ResumeAck{cancelled}`, and the device keeps dialling the peer with backoff. A `Cancel` for a transfer that is already gone is answered with `CancelAck`, so two devices that cancelled at the same time clear each other's tombstones. A tombstone for a device that is no longer a contact is dropped.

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
| storage_full, source_unavailable, busy, paused, internal, unknown | Pause | Paused (retries) | Paused (retries) |
| bad_certificate, not_contact | Block | Failed + key warning | Failed + key warning |
| protocol_version, bad_message, unsupported, unknown_transfer, cancelled, source_changed, too_large, verification_failed | Fail | Failed (Send again) | Failed |
| Local: OS stopped the app, network lost | – | Paused (SPEC invariant 8) | Paused |
| Local: hold expired (`HoldExpired` / `expired`) | – | Expired (Send again) | – |
| Local: hold quota exceeded (`quota_exceeded`) | – | Failed | – |
| Success | – | Sending → Delivered | Receiving → Saved |

`storage_full` (fault case 8): the write that hits a full volume stops the pull; R checkpoints what it has, sends `Error{transfer_id, storage_full}`, shows Paused, and tries again after 1 s doubling to 30 s (`Resume` → `ResumeAck` → pull). Nothing is lost or corrupted, and the transfer continues by itself once space is free. A full volume under the state directory is treated the same way. `paused` is new in this revision; a peer that does not know it decodes it as `unknown`, which has the same disposition.

`verification_failed`: R re-requests a leaf that fails verification up to 3 times, then cancels with this code. A cancelled transfer has no SPEC §7 state; how the UI shows it is an open question for synk-ui (P10).

## 5. Chunk scheme

- **Leaf**: `2^leaf_log2` bytes, v1 senders use 18 (256 KiB); the last leaf may be short; an empty file has 0 leaves. Receivers must accept 18 and may reject other values (10..=24 are describable) with `Unsupported`.
- **Tree**: every leaf is an aligned, complete subtree of the file's standard BLAKE3 tree. Leaf CV = `Hasher::new().set_input_offset(i << leaf_log2).update(leaf).finalize_non_root()`. Root = merge of CVs following BLAKE3's split rule (`hazmat::left_subtree_len`), finished with `merge_subtrees_root` — equal to `blake3::hash(file)` (unit-tested for 0 B, 1 B, chunk ± 1, leaf ± 1, k·leaf ± 1 for k up to 33, and the 256 KiB size). Files with one leaf: the leaf is checked against the root directly; manifest empty.
- **Manifest**: concatenated leaf CVs, 32 B per leaf (5 GB file: 19,074 leaves, 610,368 B). Fetched first via `LaneRequest::Manifest`, verified against the root before any leaf is accepted, persisted, then read from disk (32 B per leaf look-up), so memory stays flat.
- **Verification**: each leaf is checked against its CV as it arrives (any order, any lane); the whole file is checked against the root before rename (re-hash leaf by leaf from disk, each leaf hashed once: its CV is compared with the manifest and the CVs computed from disk are merged into the root that must equal the offered one; a mismatching leaf found here is re-requested, not the whole file — this is how a partial file corrupted on disk is repaired, fault case 5).
- **Adaptive size vs fixed tree**: the tree never changes. What adapts is the *request size* (a byte budget of 1..64 full leaves per `LeafRequest`, 256 KiB..16 MiB), the *lane count* (1..16), and the *pipeline depth* (1..4), per pull, while it runs, from the selected path's rate, round trip, and loss (`PathStats`) and from stalls (engine `policy`, receiver only; nothing on the wire changes). The rate puts a pull in one of five levels: < 64 KiB/s 1 lane × 1 leaf; < 1 MiB/s 2 × 1; < 8 MiB/s 4 × 2; < 64 MiB/s 4 × 4; above 8 × 2 (all at depth 2). Smoothed loss of the receiver's own packets ≥ 4 % (cleared below 2 %) doubles the lanes; a long round trip deepens the pipeline until 1.25 × the bandwidth-delay product is queued; a stall (nothing for 4 × RTT, ≥ 2 s) steps down at once. Every pull starts at 2 × 1 × 2 (1 MiB in flight) and climbs; one level per decision, up after 3 samples 25 % above the level (1 while starting), down after 2 samples 25 % below, a new plan held 2 samples; a path change (Direct ↔ Relayed, new address) drops old measurements. Requests already sent are never withdrawn: a retiring lane finishes its pipeline. With adaptation off (`Tuning::adaptive = false`) the plan is fixed (default 4 lanes, 4 leaves, depth 2). In both cases lanes × depth × leaves never exceeds `max_in_flight_leaves` (32 leaves = 8 MiB), so bytes sent twice because of an interruption are bounded by the requests in flight when it happened: at most 32 leaves (8 MiB), and on slow links the policy keeps it at 2–4 leaves, usually far fewer. A leaf that was verified is never sent again, whether or not the checkpoint that records it had been written (§6 "Recovery"). If finer granularity is ever needed, a leaf's CV can be split into its children's CVs (the tree allows any power-of-two split), without changing the root.
- **Compression** (direct and relayed only): zstd per leaf, one zstd frame per payload (content size stated, no checksum), `encoding = 1`, `raw_len` = leaf length; level 1 by default (`Tuning::zstd_level`). S decides per file from the first leaves it serves (512 KiB, or the whole file): they are compressed (and sent compressed when smaller), and if they shrank < 5 % the rest of the file goes raw; files whose extension or first bytes say they are already compressed (video, audio, JPEG/PNG/WebP/HEIC/GIF, zip/gz/xz/zst/7z/rar/bz2, apk/jar/docx…) are never compressed; PDF is decided by the sample. Per leaf, S sends raw if the frame is not strictly smaller. R requests with `zstd: true` (unless `Tuning::compression` is off), accepts a frame only if it is one complete zstd frame of at most `ZSTD_compressBound(leaf length)` bytes that decodes into exactly `raw_len` bytes — decoded single-pass into a buffer of exactly that size, so a frame that would inflate further is stopped at its first extra byte and costs at most one leaf of memory — then verifies the raw bytes as always. A leaf frame with the right file and index but a wrong `raw_len`, a raw payload whose `wire_len ≠ raw_len`, an unrequested or undecodable zstd payload, or one that fails verification is read past and requested again like a corrupt leaf (`verification_failed` after 3 re-requests); a `wire_len` above the bound for a full leaf is not read: that leaf counts the same, the lane's other outstanding leaves are requested again, and the stream is abandoned. Hashes are over raw bytes, so compression never affects verification or resume. Both sides report raw and wire bytes per transfer (`TransferEvent::Compression`) for Transfer details.
- **Small files**: one `Offer` carries up to 10,000 files; single-leaf files need no manifest round trip; a `LeafRequest` may list leaves from many files and its size is a byte budget (leaves per request × 256 KiB, at most 64 leaves and 1024 items), so 64 files of a few KB share one request; `Delivered` batches file indices; resume state is per transfer, not per file.
- **Hold segments**: 16 leaves (4 MiB) per stored object (`HOLD_LEAVES_PER_SEGMENT`). 5 GB → 1,193 segments.

## 6. Resume state

Implemented by `synk_core::store::FileStore` (task 4); the engine reaches it only through the `TransferStore` trait.

```
<state-dir>/transfers/<transfer_id, 32 hex digits>/offer.cbor     commit point: no offer.cbor, no transfer
                                                  /source.cbor    sender only
                                                  /m<i>.cvs       manifest of file i (raw leaf CVs)
                                                  /state.cbor     replaced at every checkpoint
<state-dir>/peers/<hash of device key>.cbor       highest certificate generation seen (§4.2)
```

The state directory is app-private. Every file is written atomically: write `<file>.tmp` → `fsync` it → `rename` over `<file>` → `fsync` the directory. A reader sees the old file or the new one, never a mixture, wherever a kill or power loss falls (a `.tmp` left behind is deleted at the next start). A transfer exists once its `offer.cbor` is written and is removed by deleting `offer.cbor` first; a directory without one is garbage and is deleted at the next start. A `state.cbor` that is missing or does not decode is treated as "nothing verified, nothing reserved". Records are CBOR maps; unknown fields are ignored and new fields default, so later tasks add fields without a migration. A state file never claims data that is not already durable.

**Receiver**

| File | Content | Written |
|---|---|---|
| `offer.cbor` | The `Offer`, peer device key, save directory, the reserved name of every file (empty while deferred), the defer reason | When the offer is deferred (before `Defer`), and with the names when it is accepted: after the names are chosen and **before** their `.synkpart` files are created, so a partial file under a recorded name always belongs to this transfer. Before `Accept` in any case |
| `m<i>.cvs` | Manifest of file *i*, already verified against its root | Before any leaf of file *i* is reserved or requested. Read back 32 bytes per leaf; checked against the root again at every start |
| `state.cbor` | Per file: `verified` and `reserved` index sets, `saving_as` (final name about to be used), `saved` (final name used), `failed`. Per transfer: `paused` (by the user), `cancel` (tombstone: reason and code of the `Cancel` to send) | At each checkpoint |
| `<save-dir>/<name>.synkpart` | Leaf data at its offset (created sparse at full size) | As leaves verify (no fsync per leaf) |

`DeliveredAck`s are not stored: `Delivered` is repeated until acknowledged (§4.4), and the directory is removed when every saved file is acknowledged. Hold ids and the route are left for task 10.

**Checkpoint** (every ~1 s while data arrives, after 32 MiB, when a window must be reserved, before `Resume`, and on pause, shutdown, and every end of a pull), strictly in this order:

1. take a snapshot of the verified sets (and choose the next window to reserve);
2. `fdatasync` every `.synkpart` written since the last checkpoint;
3. write `state.cbor` with the snapshot and the enlarged `reserved` sets;
4. release the newly reserved requests to the lanes;
5. **then** emit the progress event and the `Progress` message (SPEC invariant 3). Progress is therefore reported about once per second, and what was reported is still there after a kill.

The snapshot is taken before the sync: a leaf written while the sync runs is not claimed until the next checkpoint. Checkpoints of one transfer never overlap.

**Reservation.** A leaf is requested only when it is inside the persisted `reserved` set. Leaves are reserved in windows of ≥ 32 MiB, ahead of the lanes (the next window is written when fewer than two plans' worth — 2 × lanes × depth × leaves per request, at least 4 — reserved leaves are waiting), so reserving costs about one state write per 32 MiB and no waiting. Lanes cut each request from the reserved leaves when they send it, so a plan that changes mid-pull changes only the size of later requests and the low-water mark, never which leaves may be requested.

**Saving a file.** When the last leaf of a file verified: re-hash the whole `.synkpart` against the root (§5; leaves that fail go back to the lanes) → `fsync` it → write the final name to `saving_as` (checkpoint) → hard-link the partial file to that name and unlink it (never over an existing file; if the name was taken meanwhile another is chosen and recorded first) → `fsync` the directory → write `saved` (checkpoint) → emit the event and send `Delivered`. Complete files are saved without a connection too.

**Recovery** runs when a stored transfer is loaded at start-up, before the first connection is accepted, and again before every pull (after any reconnect). Per file that is not saved:

| Found | Done |
|---|---|
| `saving_as` set, partial file and final file are the same inode | unlink the partial file; the file is saved |
| `saving_as` set, partial file gone, final file exists and hashes to the root | the file is saved (a file of another origin under that name does not match and is left alone) |
| `saving_as` set, partial file present, not linked | the move did not happen; continue below |
| `.synkpart` missing | create it again; `verified` and `reserved` are emptied (the file starts over) |
| `.synkpart` has the wrong length | resize it; every leaf in `verified` or `reserved` is checked again from disk |
| manifest missing or not matching the root | drop it; it is fetched again before any leaf is requested |
| otherwise | for leaves in `reserved \ verified`: read them from `.synkpart` and verify against the manifest — matches become verified with no network traffic, the others are requested again |

Leaves outside `reserved` were never requested, so they are never read. Leaves in `verified` are trusted until the whole-file check, which finds a leaf damaged on disk and has exactly that leaf sent again (fault case 5). Unverified bytes on disk are never trusted (SPEC invariant 2), and what is sent again after a kill is limited to the requests that were in flight. Recovery ends with a checkpoint, so its findings are durable (and reported) before anything is stated to the sender. A transfer with a tombstone is not continued: its partial files are removed again and its `Cancel` is repeated (§4.4). A transfer whose files are all saved only repeats `Delivered`.

**Disk full.** A write that fails with "no space" (partial file or state) pauses the transfer with `storage_full` (§4.5); the retry runs the recovery above first.

**Sender**

| File | Content | Written |
|---|---|---|
| `m<i>.cvs` | Manifest of file *i* | After hashing file *i*, before `offer.cbor` |
| `source.cbor` | Per file: how to find it again (`path` today; fields for a macOS security-scoped bookmark and an Android persisted content URI are reserved), size, and modification time (seconds and nanoseconds) at offer time | Just before `offer.cbor` |
| `offer.cbor` | The `Offer` and receiver device key | After the above, before `state.cbor` and before `Offer` is sent |
| `state.cbor` | `status` (offered / accepted / deferred / delivered) and the defer reason; per file: `delivered`, `failed`, the `verified` set last reported by R; `paused`; `cancel` (tombstone). Task 10 adds per file: `hold_id`, HPKE `enc`, content key, uploaded segment set, header uploaded, expiry | Before the change is reported or acknowledged: on `Accept`/`Defer`, on every `Progress` (before the progress event), on `Delivered` (before `DeliveredAck`), on pause, on cancel |

A send that is interrupted before its `offer.cbor` exists (while hashing) leaves nothing behind and is not continued; the app must issue it again.

S re-checks every leaf it reads against its own manifest before sending or encrypting it; a mismatch means the file changed → `SourceChanged` (this also guarantees an encrypted leaf is never produced twice from different plaintext under the same nonce, §7).

**Sender recovery** (at start-up and before every `ResumeAck`), per file still to be delivered: missing, not a regular file, or another size → changed. Same size and modification time and a stored manifest that matches the root → unchanged. Otherwise (the time differs, or the manifest is missing or damaged) the file is hashed again: the offered root → unchanged (the manifest and time are stored again, so a mere `touch` costs one re-hash), another root → changed. A file that cannot be read for another reason is unavailable for now (`source_unavailable`, Pause). Changed files are marked `failed` and listed as `unavailable` in `ResumeAck`; when no file is left to deliver the transfer fails as a whole: S writes a tombstone and sends `Cancel{failed, source_changed}`, so both sides end Failed with that code. A missing `state.cbor` loads as "offered, nothing delivered": the repeated `Offer` and R's `Resume` restore the rest.

Delivery and an acknowledged cancel remove the directory.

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
| Create | `POST /v1/holds` `CreateHoldRequest` → 201 `HoldStatus` | 403 `forbidden` if R is not S's connected contact (same answer for an unknown key and for S itself); 400 unless `leaf_log2` = 18 (v1 servers accept only that, so a segment is at most 4 MiB + 256 B) and `header_len` is 1..=8 MiB; `quota_exceeded` (see below) before any byte is accepted |
| Header | `PUT /v1/holds/{id}/header` (octet-stream, CBOR envelope, ≤ 8 MiB) → 204 | Body length must equal `header_len`; idempotent (a repeat is accepted and not rewritten) |
| Segment | `PUT /v1/holds/{id}/chunks/{s}` (octet-stream) → 204 | `s` decimal in `0..chunk_count` (else 400); body length must equal `held_segment_len(s)` (else 400); idempotent (a stored segment is never rewritten); any order; resumable per segment |
| Status | `GET /v1/holds/{id}` → `HoldStatus{uploaded, header_uploaded, state, expires_at}` | S resumes by uploading `missing(uploaded)`; `state` is the effective state (an expired hold shows `expired` before the sweeper marks it) |
| Complete | `POST /v1/holds/{id}/complete` → `HoldStatus` | Requires header + all segments (409 `conflict` saying what is missing) and the pair still connected (403); sets `completed_at`, `expires_at = +24 h`; pushes `HoldReady` to R (event + FCM). Repeating it on a ready hold returns the status and notifies nobody |
| List | `GET /v1/holds?role=receiver` / `?role=sender` | `role` required (400). Receiver: ready, unexpired holds only. Sender: every hold incl. tombstones, newest first. At most 1,000 |
| Header | `GET /v1/holds/{id}/header` | R verifies signature, opens HPKE, checks manifest vs root |
| Segment | `GET /v1/holds/{id}/chunks/{s}` (supports `Range` at sealed-leaf boundaries) | R verifies AEAD, then leaf CV; checkpoints like the direct route. `Range`: one `bytes=a-b` or `bytes=a-` that starts and ends on sealed-leaf boundaries of that segment (`LeafLayout::held_leaf_range`, `held_range_is_aligned`) → 206 with `Content-Range`; anything else → 416 |
| Delivered | `POST /v1/holds/{id}/delivered` → 204 | R, after whole-file root check and rename; server deletes objects immediately, keeps a tombstone, sends `HoldDelivered` to S. A repeat is a no-op 204; after expiry 410 |
| Cancel | `DELETE /v1/holds/{id}` → 204 | S; objects deleted. Cancelling a hold that already ended is a no-op 204. R is not notified (a later download gets 409) |

Expiry is enforced by the server's sweeper and on every read (`expired` error, never served). Incomplete uploads idle for 24 h are dropped. S shows "Held · N h left" from `expires_at`; on `HoldExpired` S shows Expired with Send again.

**Server behaviour (task 9: `server/src/routes/holds.rs`, `db/holds.rs`, `holds.rs`, `storage.rs`, `migrations/0004_holds.sql`).**

- **Who may do what.** Only S uploads, completes, and cancels; only R downloads and confirms. The other party gets 403 `forbidden`; anyone else 404 `not_found` (also for malformed ids). R sees nothing of a hold (404) until it is complete. A hold whose sender or receiver was released is 404 for both.
- **State errors.** A write to a hold that is no longer uploading: ready → 409 `conflict`; delivered or cancelled → 409; expired (24 h after completion, or upload idle 24 h) → 410 `expired`. A download of a hold that is not ready: expired → 410, delivered/cancelled → 409. Expiry is checked on every request from the stored deadlines, so an expired hold is never served even if the sweeper is behind; a download that started before the deadline finishes.
- **Bodies.** `Content-Length` is required on uploads (411 otherwise) and must equal the expected length, so a wrong length is refused before any byte is accepted. Each upload body (≤ 8 MiB header, ≤ 4 MiB + 256 B segment) is read once into memory and written to storage; downloads are streamed from storage in small pieces. JSON bodies keep the global 16 KiB limit.
- **Quotas** (config, checked at create, before any byte): per file, plaintext `size` > `SYNK_HOLD_MAX_FILE_BYTES` (default 5,000,000,000) → 413 `quota_exceeded`; per sender, plaintext sizes of S's open holds (uploading and not idle-expired, or ready and not expired) plus this one > `SYNK_HOLD_MAX_SENDER_BYTES` (default 20,000,000,000) → 409 `quota_exceeded`. Creates of one sender are serialised by a transaction-scoped advisory lock, so concurrent creates cannot both pass the limit. Delivery, cancel, and expiry release quota at once (expiry even before the sweeper runs).
- **Storage.** Objects are `<prefix>/<hold id as 32 hex digits>/header` and `…/s<segment index>` (nothing identifying), in an S3-compatible bucket (`SYNK_HOLD_STORAGE=s3`: custom endpoint, path-style addressing by default, through the `object_store` crate) or a local directory (`fs`, development and tests). The database records an object only after the store confirmed it. A storage failure answers 503 (`internal`, retry later).
- **Lifecycle and tombstones.** `held_files.state`: `uploading → ready → delivered | expired`, and `uploading | ready → cancelled`; an upload idle 24 h also ends `expired` (with `completed_at` null). Every transition is a compare-and-set `UPDATE`, so exactly one request or sweeper instance performs it and sends its notification. A terminal row is a tombstone (no objects) kept 7 days (`SYNK_HOLD_TOMBSTONE_SECS`) so S can learn the outcome later; after that the hold is 404.
- **Sweeper** (`holds::sweep`, every `SYNK_HOLD_SWEEP_INTERVAL_SECS` = 300 s; idempotent, safe on several instances): ready holds past `expires_at` → `expired` (`HoldExpired` to S); uploads idle past 24 h → `expired` (`HoldExpired` to S); open holds of a released sender or receiver → `cancelled` (no event); deletes the objects of every terminal hold until deletion is confirmed (`objects_deleted_at`); deletes tombstones after the retention, or at once for released devices, deleting the hold's objects once more first (removes an object a racing upload stored after the terminal transition). A bucket lifecycle rule is the third safety net (deployment, task 20).
- **Events.** `holds::HoldNotifier` (`hold_ready` → R, `hold_delivered` → S, `hold_expired` → S, by `devices.id`) is called after the change commits. The server wires it to its own event bus (`AppState::with_holds`), so each call becomes a `HoldReady` / `HoldDelivered` / `HoldExpired` event on that device's open `/v1/events` connections (live only, like every event: a device that was offline re-reads its holds after connecting). The FCM wake-up on completion is marked `TASK 18 HOOK` in `routes/holds.rs`.
- **Rate limits.** Create 30/h/device; every other hold call 6,000/min/device (a 5 GB file is 1,193 segment uploads).
- **Logs.** Hold ids (short form), sizes, segment indices, and device row ids; never keys, tokens, or object bytes.

## 8. Server API

### 8.1 Transport

HTTPS (TLS 1.3, terminated by the reverse proxy; axum behind it) with JSON bodies, `application/octet-stream` for held objects, header `synk-protocol: 1` (missing → 400 `bad_request`; unsupported → 400 `unsupported_version`), `Authorization: Bearer <session>` on everything except the challenge/register/login calls. Server events over a WebSocket at `/v1/events` (JSON text frames, `ServerEvent`, tagged by `type`; unknown types decode as `unknown`). Byte values are unpadded base64url strings; times are Unix seconds. Secrets (invite tokens, push tokens) only in bodies, never in paths or query strings.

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
| | `DELETE /v1/invites/{invite_id}` | – → 204 (idempotent; another device's or unknown id → 404; used → 409) | session | 7 |
| | `POST /v1/invites/preview` | `InviteTokenRequest` → `InvitePreview` (owner username, device key, cert; consumes nothing) | session | 7 |
| | `POST /v1/invites/accept` | `InviteTokenRequest` → `AcceptInviteResponse` | session | 7 |
| Presence | `PUT /v1/presence` | `PublishPresenceRequest` → 204 (`addr.transport_key` must be the caller's current key) | session | 8 |
| | `GET /v1/presence/{device_key}` | – → `PresenceResponse` (404 for non-contacts, same as an unknown key) | session | 8 |
| Events | `GET /v1/events` (WebSocket) | server → `ServerEvent`, first frame `PresenceSnapshot`; closes with `event_close` codes | session in the upgrade's `Authorization` header | 8 |
| Relay | `GET /relay` on the relay host (WebSocket, iroh relay protocol), QAD UDP 7842 | iroh-relay | endpoint id = current transport key of an active device | 8 |
| Hold | §7.3 | | session | 9 |
| Push | `PUT /v1/push-token` / `DELETE /v1/push-token` | `PushTokenRequest` → 204 | session | 18 |
| Errors | any non-2xx | `ApiError {code, message, retry_after_secs?}` | – | all |

Behaviour notes for the server tasks:

- **Challenges**: single use, 60 s expiry (config), bound to purpose and subject (username + device key, transport key, or session). A replayed or reused nonce fails with `unauthorized`; see §3.3 for expired and mismatched challenges.
- **Contacts** (task 7, `server/migrations/0002_contacts.sql`):
  - Storage: `contact_edges(from_device → devices.id, to_username, to_device → devices.id NULL, created_at)`, one row per (adder, typed username). `to_device` is the active owner of the username when the edge was made, or NULL if there was none. Two devices are **connected** only when each has an edge bound to the other and both are active (mutual add, or an accepted invite, which writes both edges).
  - `POST /v1/contacts` returns `waiting` whether or not the username exists unless it completes a mutual pair; the same queries run either way and the waiting entry looks the same. A one-sided add is invisible to the target (no list entry, no event, no count). Adding yourself → 400. Re-adding is idempotent (`waiting` stays `waiting`; a connected contact answers `connected` with the contact).
  - An add of a username nobody owns is kept by name; if someone later registers that username and adds the adder back (or an invite between them is accepted), the edge binds to that device and they connect. The pinned device key protects later sessions, not this first binding (R12).
  - Every add, remove, and invite accept takes a transaction-scoped advisory lock on the pair of usernames, so concurrent mutual adds cannot both miss each other.
  - `ContactList` returns connected `Contact`s (username, device key, current cert, `since` = when the pair became connected) and the caller's own `WaitingAdd`s (username only — no key, so a waiting entry reveals nothing).
  - `POST /v1/contacts/remove` → 204 always: connected → both edges deleted (both sides lose the contact; a new add starts over as waiting); waiting → the caller's edge withdrawn; nothing to remove → no-op. It never touches another person's one-sided add of the caller.
- **Invites** (task 7): `invites(id, token_hash UNIQUE, owner_device, created_at, expires_at, used_by, used_at, cancelled_at)`. Tokens are 256 random bits, returned once by `POST /v1/invites` (with `app_link` `synk://i/<token>` and, when `SYNK_PUBLIC_DOMAIN` is set, `link` `https://<domain>/i/<token>`), stored only as SHA-256 (`"synk/invite-token\0" || token`), single use, 7-day expiry (`SYNK_INVITE_TTL_SECS`), cancellable and listable (without tokens) by the owner only. Tokens travel only in bodies and are never logged.
  - Preview and accept answer: unknown token, cancelled invite, or released owner → 404 `not_found`; used → 409 `conflict`; expired → 410 `expired`; owner accepting their own → 400 `bad_request`.
  - Accept locks the invite row (`FOR UPDATE`), writes both edges, and marks the invite used in one transaction: of concurrent accepts exactly one wins, the rest get 409. If the two are **already connected**, accept answers 200 with the contact and leaves the invite unused (it can still connect someone else). A retry by the device that used it answers 200 while they are still connected.
  - Expired invites are deleted by the maintenance job 30 days after `expires_at`.
- **Release** (90 days without login): in the same transaction that releases the device, its sessions are deleted, every contact edge from or to it is deleted (it disappears from every list, connected or waiting), and its open invites are cancelled. Contact and invite queries also require both devices to be active. A later owner of the username is a stranger and starts from nothing.
- **Internal API** for presence and holds: `db::contacts::are_connected(a, b)` and `db::contacts::connected_contacts_of(device)` (by `devices.id`). The task 8 hooks are wired: `events::contacts_connected`, `events::contact_removed`, `events::cert_rotated`, `events::devices_released`. Any area sends an event with `state.events.publish_to(device_id, event)`; `events::Events` also implements the hold store's `HoldNotifier` (`HoldReady` to the receiver, `HoldDelivered` / `HoldExpired` to the sender).
- **Presence** (task 8, `server/src/presence.rs`, in memory):
  - A device is *online* while at least one relay connection is admitted for its current transport key (`AccessControl::on_connect` / `on_disconnect`, same process; several connections per device are counted).
  - `PUT /v1/presence` → 204. `addr.transport_key` must be the caller's current transport key, `relay_url` an http(s) URL of at most 512 bytes, `direct_addrs` at most 32 `ip:port` entries; otherwise 400. The address is served only while the device is online. Online without an address, or with one published for another key (a rotation in between), the server reports `{transport_key: connected key, relay_url: SYNK_RELAY_PUBLIC_URL, direct_addrs: []}`. An address published while offline, or left by a disconnect, is kept for `SYNK_PRESENCE_ADDR_TTL_SECS` (300 s) after the later of the publish and the disconnect, then dropped; a rotation drops it at once. A server restart loses presence: devices reconnect to the relay within seconds and must publish again, so a client publishes after every relay (re)connect and every address change.
  - `GET /v1/presence/{device_key}` → `PresenceResponse` for a connected contact only. Unknown or malformed key, released device, a one-sided add in either direction, a stranger, or the caller itself all get the same 404 `not_found` body from the same single indexed query.
  - Every change (relay connect, last disconnect, publish while online) sends the device's *current* state to its connected contacts: `ContactOnline{device_key, addr}` or `ContactOffline{device_key}`. State is read and queued under one lock, so the last event a contact receives about a device is its latest state.
- **Events** (task 8, `GET /v1/events`, `server/src/events.rs`, `routes/events.rs`):
  - Authentication: `Authorization: Bearer <session>` and `synk-protocol: 1` on the WebSocket upgrade request, like every other call. Never a token in the URL (no query parameter), so proxies and access logs never see it. Native clients set headers on the upgrade (Dart `WebSocket.connect(url, headers: …)`, tokio-tungstenite); browsers are not clients. No or expired session → 401 before the upgrade; a GET without upgrade → 400.
  - The first frame is `PresenceSnapshot{contacts}`: a `PresenceResponse` for every connected contact, offline ones too. The connection is subscribed before the snapshot is read, so nothing in between is lost. Then one JSON text frame per event. Delivery is live only: nothing is replayed after a reconnect, so a client replaces its presence cache with the snapshot and re-reads `GET /v1/contacts` (and its holds, task 10) after every connect.
  - Recipients: `ContactOnline` / `ContactOffline` / `ContactCertRotated{cert}` → the device's connected contacts. `ContactConnected{contact}` → both sides, each with the other, followed by the other's `ContactOnline` if it is online (sent again when an add or accept finds the pair already connected). `ContactRemoved{device_key}` → both sides of a removal, and every former contact of a released device. `HoldReady` → receiver, `HoldDelivered` / `HoldExpired` → sender (task 9). A one-sided add, a stranger, or the device itself never receives any of these about it.
  - Slow and dead clients: each connection has a queue of `SYNK_EVENTS_QUEUE` (256) events and publishing never waits; a full queue closes that connection with 4008 `TOO_SLOW` (the client reconnects at once and gets a fresh snapshot), so one slow client never delays another. Each write must finish within `SYNK_EVENTS_WRITE_TIMEOUT_SECS` (10 s). The server pings every `SYNK_EVENTS_PING_SECS` (30 s) and drops a client that left two pings unanswered.
  - Session expiry: the session is re-checked at every ping; expired, deleted, or released → close 4001 `SESSION_ENDED` (log in, then reconnect). Release closes the device's event connections at once.
  - At most `SYNK_EVENTS_MAX_PER_DEVICE` (4) connections per device; a new one closes the oldest with 4009 `REPLACED` (do not reconnect). Codes: `synk_proto::api::event_close`. Any other close (network loss, 1001 shutdown, 1011 internal error) → reconnect with backoff.
- **Relay access** (task 8, `server/src/relay.rs`, the only server module that imports `iroh-relay` and `iroh-base`):
  - `on_connect` admits `request.endpoint_id()` (proven by the relay handshake) if it is the current transport key of an active device (one indexed query per connect); otherwise `Access::Deny{reason: "not a registered device"}`, which clients read from `RelayStatus::auth_denied_reason`. Over the connect limit → `"too many connection attempts"`; database unavailable → `"relay access check unavailable"`. No relay auth token.
  - Revocation: a certificate rotation queues `ContactCertRotated`, drops the published address, and closes at once every live relay connection of the device that uses another key; a release closes all of them. The old key is refused at its next connect. A connect that races a rotation (admitted with the old key just before the new one was stored) is closed by an audit that re-checks every live connection's key every `SYNK_RELAY_AUDIT_SECS` (60 s).
  - Limits: per-client receive rate `SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC` (default 8 MiB/s, burst `SYNK_RELAY_CLIENT_RX_BURST_BYTES` 16 MiB, `off` to disable). This is a fairness cap, not a measured number; task 19 sets it from the network profiles. Connects: 30/min per transport key, and 300/min per client IP when `SYNK_TRUST_FORWARDED_FOR` is set and the proxy appends `X-Forwarded-For` (the relay hook does not see the peer address otherwise; iroh-relay 1.4.1 does not implement `accept_conn_limit`, so a per-IP connection limit on a direct deployment belongs in the firewall).
  - Logs: device row ids only. iroh-relay logs endpoint-id prefixes at DEBUG/TRACE and in an INFO span, so `relay::cap_dependency_logs` holds the iroh crates at WARN whatever `SYNK_LOG` says (`tests/logs.rs` fails without it).
- **Relay deployment** (decided in task 8; task 20 builds it):
  - Listeners, apart from the API (R7): plain HTTP `SYNK_RELAY_HTTP_ADDR` (default `127.0.0.1:3340`), optional HTTPS `SYNK_RELAY_HTTPS_ADDR`, QUIC address discovery `SYNK_RELAY_QUIC_ADDR` (UDP). Certificate: `SYNK_RELAY_CERT` = `none` (default) | `self-signed` (development and tests only; clients must skip verification) | `files` (`SYNK_RELAY_CERT_PATH` PEM chain, `SYNK_RELAY_KEY_PATH` PEM key, re-read every `SYNK_RELAY_CERT_RELOAD_SECS`, so renewals apply without a restart). HTTPS and QAD need a certificate. `SYNK_RELAY_ENABLED=false` runs the API without the relay.
  - **Production (chosen): the reverse proxy terminates TLS for the relay too**, as for the API. Dedicated host `relay.<domain>` (QAD's certificate must match the relay URL's host, and the relay serves its own `/`, `/healthz`, `/ping`). Proxy: `https://relay.<domain>/*` → `http://127.0.0.1:3340` with WebSocket upgrade pass-through (HTTP/1.1 to the backend, `Upgrade` and `Connection` headers forwarded), no response buffering, idle timeout ≥ 120 s (the relay pings each client about every 15 s), `X-Forwarded-For` appended (and `SYNK_TRUST_FORWARDED_FOR=true`). `http://relay.<domain>/generate_204` is passed to the same backend *without* the HTTP→HTTPS redirect (iroh's captive-portal probe; nothing breaks without it). The relay process reads the proxy's certificate files for QAD: `SYNK_RELAY_CERT=files`, `SYNK_RELAY_QUIC_ADDR=0.0.0.0:7842`. `SYNK_RELAY_PUBLIC_URL=https://relay.<domain>`. Behind a proxy the relay handshake cannot bind to TLS keying material and uses its challenge instead (one more round trip per relay connect).
  - Alternative (supported, not chosen): the relay terminates TLS itself on its own IP or host: `SYNK_RELAY_HTTPS_ADDR=0.0.0.0:443`, `SYNK_RELAY_HTTP_ADDR=0.0.0.0:80` (then only the captive-portal probe), same `files` certificate. It cannot share port 443 with the API on one IP.
  - Ports to open: TCP 443 (proxy: API and relay hosts), TCP 80 (ACME and `/generate_204`), UDP 7842 (QAD, straight to the server process). The relay's 3340 and the API's 8080 stay on localhost.
  - Clients: the engine's `RelayMode::custom([url])` assumes QAD on UDP 7842 of the relay host; another port needs `RelayConfig::new(url, Some(RelayQuicConfig::new(port)))` in `synk-core::net`.
  - Development: defaults (`SYNK_RELAY_CERT=none`), relay at `http://127.0.0.1:3340`, no QAD.
- **More than one server instance** (not needed for v1, one VM): presence and events sit behind `presence::PresenceStore` and `events::EventBus` (synchronous traits whose implementations keep a local view and never block). The in-memory implementations are per process: with two instances a device connected to instance A's relay is offline as seen from B, and an event published on A reaches only connections on A. To scale out: carry `publish_to` and presence changes over PostgreSQL `LISTEN/NOTIFY` (each instance applies them to its local view and delivers to its own connections), replace the in-process ordering lock with per-device version numbers, and route each device's relay connection to one instance (or give each instance its own relay URL). Rate limits are per process as well.
- **Rate limits** (config, `server/.env.example`; in-memory fixed windows per process): register challenge 5/min/IP; register 10/min/IP; login (challenge and login) 10/min/transport key and 60/min/IP; certs (challenge and rotate) 10/h/device; contact add 20/h and 100/day per device and 100/h/IP; invite preview/accept (shared) 10/min/device and 30/h/IP; invite create 20/h/device; other contact/invite calls 120/min/device; presence GET 60/min/device, presence PUT 60/min/device, event connections 30/min/device, relay connects 30/min/transport key and 300/min/IP behind a trusted proxy (task 8); hold create 30/h/device and other hold calls 6,000/min/device (task 9).
- **Logs**: never keys, tokens, signatures, nonces, chunk bytes; usernames at debug only.

### 8.3 Client (engine server link, task 22)

`synk_core::link::ServerLink` is the one client of this API (the app through FFI, `synk-cli`):

- **Requests**: `synk-protocol: 1` on every request, `Authorization: Bearer` on authenticated ones, TLS 1.2/1.3 with rustls + ring (no OpenSSL), roots compiled in (`webpki-roots`) unless configured otherwise (the CLI uses the operating system's verifier). Retries: a request that never reached the server (connect failure) is retried; `rate_limited` waits `retry_after_secs` (up to 60 s) and retries; timeouts and 5xx are retried only for calls that are safe to repeat (reads, contact add/remove, invite accept and cancel, presence, hold uploads); single-use calls (`/register`, `/login`, `/certs`, invite create, hold create) are not repeated blindly. Default: 4 attempts, 0.5 s doubling to 8 s.
- **Session**: a session expiring within 60 s is renewed before use; a `401` on any call logs in again (transport key, no prompt) and repeats the call once. A login refused for the current key (and the pending one, if any) means the device was released or replaced: link state *unauthorised*. An unclear registration (network failure after `POST /v1/register`, or `409` at the challenge) is resolved by a login: if the server knows the transport key, the registration happened and is recorded from the login answer.
- **Event stream**: reconnects with jittered backoff (0.5 s doubling to 30 s); considered dead after 75 s without any frame (pings included); `SESSION_ENDED` → log in and reconnect; `TOO_SLOW` → reconnect at once; `REPLACED` → no reconnect until asked (link state *replaced*; presence is then read with `GET /v1/presence/{key}`); any other close or error → backoff. The first frame must be `PresenceSnapshot` (else the connection is dropped); after it the client replaces its presence cache, re-reads `GET /v1/contacts` (applying pins, disconnecting contacts that are gone), notifies the held route's hook (task 10 re-reads holds there), and publishes its presence again (the server may have restarted). While the stream is connected its presence is authoritative (offline means offline); while it is down, the address book asks `GET /v1/presence/{key}` before a dial.
- **Online contacts**: `ContactOnline` (or a contact found online in a snapshot or a look-up) makes the engine dial that contact at once if a transfer or cancellation waits for it, instead of waiting out its reconnect backoff.
- **Removal** (decision): a contact that is removed (by either side, or released) is cut off at once: the engine closes the live connection with close code 1 and never dials it again, so the transfers in both directions end `Failed(not_contact)` on both devices.
- **Relay**: the relay URL is configuration (`SYNK_RELAY_PUBLIC_URL`; the CLI derives `https://relay.<domain>` from `https://api.<domain>`), QAD on UDP 7842. The endpoint's relay state (connecting, connected, refused with the relay's reason, e.g. "not a registered device") is reported as `LinkEvent::Relay`; an explicit refusal at start fails `Engine::start`.

## 9. Wire encoding

- **Peer control and lane requests**: `u32 BE length || CBOR` (RFC 8949, `ciborium`). Length checked against `MAX_CONTROL_FRAME` (4 MiB) before allocating. Messages are adjacently tagged `{"type": "<snake_case>", "body": {…}}`.
- **Lane responses**: `FrameHeader` (24 bytes, big-endian: kind u8, encoding u8, reserved u16 = 0, file_index u32, index u64, raw_len u32, wire_len u32) + payload. Receivers validate kind, encoding, reserved bits, index, and lengths against the layout before reading the payload; a leaf payload is read only if `wire_len` is within the zstd bound of a full leaf (§5 "Compression").
- **Server API**: JSON (`serde_json`), same serde derives.
- **Bytes**: fixed-size newtypes (`Hash`, keys, ids) and `ByteBuf` serialise as CBOR byte strings in binary formats and as unpadded base64url strings in JSON (`is_human_readable`).
- **Compatibility rules** (transfer-engine skill: adding a field must stay backward compatible): new optional fields get `#[serde(default)]`; decoders ignore unknown fields; unknown enum values decode as `Unknown`/`Other` where declared; an unknown message type decodes as `DecodeError::UnknownType`, answered with `Error{Unsupported}` and otherwise ignored. A new message type or changed meaning bumps `PROTOCOL_VERSION`; peers use the highest common version (`negotiate_version`). Breaking changes get a new ALPN.
- **Why not postcard** (the iroh ecosystem default): it is not self-describing, so adding a struct field breaks every older decoder.

## 10. Spike (task 2) and the engine that replaced it (task 3)

The task 2 spike (`net/spike.rs`, `spike-recv` / `spike-send`) proved the design and was removed in task 3. Its results (macOS 27.0, arm64, one machine; evidence, not speed claims): byte-identical 0 B / 1 B / 1 leaf / 2 leaves and 200 MiB direct; 50 MiB through a self-hosted, access-controlled relay; an unregistered sender refused by the relay; a relayed connection upgraded to a direct path by hole punching; Android cross-builds of the iroh code for aarch64, armv7, x86_64 (not run on a device).

The engine (`crates/synk-core/src/engine/`, iroh only in `net/`) implements §2, §4, §5, §6 and §9 for the direct route; the relayed route is covered by an in-process relay test. Reproduce with the CLI:

```sh
cargo build --release -p synk-cli
B=target/release/synk-cli
$B id --identity s.key --card s.card            # sender identity (software P-256 device key)
$B id --identity r.key --card r.card            # receiver identity
$B recv --identity r.key --from s.card --out OUT --card-out r.card --state-dir R   # terminal 1
$B send --identity s.key --to r.card --card-out s.card --state-dir S FILE...       # terminal 2
$B transfers --state-dir R                      # what a state directory holds
# optional on both: --relay https://relay.example
```

With `--state-dir` both commands are durable (task 4): kill either process (`kill -9`) at any time and start the same command again; it continues from the last verified leaf. Each process writes its card, with its current address, at every start (`--card-out`) and reads the other's card before every dial, which stands in for presence until task 8. `send --serve-log FILE` appends one line per leaf handed to the network (`<transfer> <file> <leaf> <bytes>`), from which the bytes sent twice are counted; `--serve-delay-us` and `--checkpoint-ms` slow a transfer down and checkpoint more often for tests.

Compression and adaptive lanes (task 5, §5) are on by default; `--tuning key=value[,key=value]` on `send` and `recv` sets any `Tuning` knob (for example `--tuning adaptive=off,lanes=8` or `--tuning compression=off`), and both print the raw and wire bytes of the transfer. Not yet implemented (later tasks): the held route (§7, tasks 9–10).

With a server (task 22, §8.3) two devices need only the server URL and each other's username; `--identity` above is a key-store directory (the same format as `<state-dir>/keys` below):

```sh
S="--server http://127.0.0.1:8080 --relay http://127.0.0.1:3340"
$B register $S --state-dir A alice
$B register $S --state-dir B bob
$B invite create $S --state-dir A                # prints the invite link (a secret)
$B invite accept $S --state-dir B synk://i/TOKEN # or: contacts add on both sides
$B recv $S --state-dir B --out OUT               # terminal 1 (accepts from contacts)
$B send $S --state-dir A @bob FILE... [--note TEXT] [--relay-only]   # terminal 2
```

Both are durable like the card mode: kill either and start it again with the same state directory (`send @bob` without files continues the unfinished sends).

## 11. Risks

| # | Risk | Mitigation / owner |
|---|---|---|
| R1 | iroh 1.x and its QUIC fork `noq` are young (multipath, NAT traversal rewritten); behaviour under loss and network switches is unproven for us. | Exact pin; everything behind `synk-core::net`; network-testing profiles in tasks 11/19 before trusting it. |
| R2 | `hpke` crate has no paid audit. | RFC 9180 test vectors in task 10; security-reviewer pass; drop-in alternative `hpke-rs` + libcrux. |
| R3 | Android scoped storage: a Rust process cannot freely create files in `Download/Synk`; `.synkpart` likely lives in app-specific storage and the finished file is published through MediaStore, which is a copy for 5 GB (time, double space) unless the platform allows a move. | Task 17 decides; may need SPEC invariant 4 wording (P8). |
| R4 | Sender must re-open the source after a kill or reboot: Android needs persisted SAF URI permissions; sandboxed macOS needs security-scoped bookmarks. Otherwise resume after reboot fails on the sender. | `source.cbor` stores a platform reference; tasks 12/17. |
| R5 | Biometric-enrolment change invalidates the device key by default (device-identity skill), which under "no recovery" means a new identity and a key-change warning for every contact. | Task 14 to weigh `setInvalidatedByBiometricEnrollment(false)` / Secure Enclave `.userPresence` vs `.biometryCurrentSet`; owner decision. |
| R6 | `fast-apple-datapath` resolves private `sendmsg_x`/`recvmsg_x` at runtime. | Fine for direct macOS distribution; disable for any App Store/iOS build. |
| R7 | Relay runs in the server process: a relay bug or overload affects the API. | Separate listener/ports; `Limits.client_rx`; can be split into its own process later without protocol changes. Task 8: own listeners (`SYNK_RELAY_*`), per-client receive cap and per-key connect limit, `SYNK_RELAY_ENABLED=false` to run the API alone (§8.2 "Relay deployment"). |
| R8 | iroh-relay `server` feature pulls ACME, rcgen, clap, toml into the server binary. | Server only; acceptable. TLS can be terminated by the relay itself or by the reverse proxy (relay then runs plain HTTP; WebSocket upgrade must pass through). Task 8 chose the reverse proxy, with the relay reading the same certificate files for QAD (§8.2 "Relay deployment"); task 20 builds it. |
| R9 | Presence = relay connection; a killed Android app is offline until FCM wakes it, so most phone-bound sends start as Held. | Expected by SPEC flow 4; switch to direct when the phone comes online. |
| R10 | Header manifest grows with file size (≈ 600 KiB per 5 GB) and is sealed as one HPKE message. | Bounded by `MAX_HEADER_LEN` (8 MiB) — enough for ~65 GB files; quotas are lower. |
| R11 | Held route without compression costs upload time for compressible files. | Measure in task 19; option: compress before encrypting with size padding (needs a SPEC/security decision). |
| R12 | Pinning trusts the server at first contact: a server that lies about a device key when two people connect could sit in the middle from then on. | Inherent in SPEC §5 (pin at connection time). A device-key fingerprint that people can compare out of band would close it; whether the "code" on the You screen (SPEC §7) is meant for that is an owner/UI decision. |
| R13 | A graceful engine shutdown waits for the transport to close; when a peer does not answer the close (it was killed or is unreachable) this takes about 3 s (iroh 1.4.1 waits out the QUIC draining period). A peer that vanished without restarting is noticed only after the transport's idle timeout (15–30 s). | Bounded; the restart case does not wait (§4.1). Task 5/19 may tune the timeouts with numbers; task 17 calls `Engine::retry_now` on connectivity changes. |

## 12. Proposed SPEC changes

Not applied; for the owner and orchestrator.

| # | Section | Proposal | Why |
|---|---|---|---|
| P1 | §5 Login; device-identity skill "Login" | Login challenge is signed by the **certified transport key**; the hardware device key signs registration and certificate rotation. | Background relay connects, FCM-woken held downloads, and reconnects cannot show an unlock prompt. App lock stays as is. |
| P2 | §5 Transport key; §5 Encryption "Held files" | The device key certifies **two** software keys (Ed25519 transport, X25519 hold) in one `DeviceCert`; held files are encrypted for the receiver's certified **hold key**. | Secure Enclave and Keystore keys are P-256 and unlock-gated; Keystore ECDH needs API 31 (minSdk is 24); decryption must work in the background. |
| P3 | §6 Data model | `devices` + `id`, `transport_key`, `hold_key`, `cert`, `cert_generation`, `released_at` (uniqueness of username/keys among active rows only; times BIGINT Unix seconds); new `sessions(token_hash, device_id, created_at, expires_at)` and `challenges(id, nonce, purpose, subject, created_at, expires_at, used_at)`; `contact_edges(from_device, to_username, to_device, created_at)` keyed by `devices.id`; `invites` + `id`, `created_at`, owner/used_by as `devices.id`; `held_files` + `leaf_log2`, `header_len`, `header_uploaded`, `created_at`, `last_activity_at`, `cancelled_at`, `state`, `ended_at`, `objects_deleted_at` (task 9), and `uploaded_chunks` as a set (a bitmap, not a count); sender/receiver as `devices.id`. | Needed by §3.3, §7.3, §8. |
| P4 | §6 Hold store; synk-server skill "using the same chunk hashes as the engine" | "Using the same chunk *indices* (leaves grouped into 4 MiB segments) as the engine"; the server never receives plaintext chunk hashes. | Plaintext hashes would let the server confirm known content. Integrity comes from exact lengths at upload and AEAD + leaf CVs at the receiver. |
| P5 | §4 invariant 6 (compression) | Compression applies to direct and relayed transfers; held data is stored uncompressed in v1. | Exact sizes for quota checks before the first chunk; no compressibility side channel to the server. Revisit with numbers (R11). |
| P6 | §4 invariant 7 | "Stream count and *request* size adapt…; the 256 KiB verification leaf is fixed per file." | Clarifies how adaptation coexists with a fixed hash tree. |
| P7 | §6 Presence | Define "reachable" as "connected to the Synk relay". | Precise and free (relay access hooks). |
| P8 | §4 invariant 4 | Allow "renamed or published (Android MediaStore)" after full verification, if task 17 confirms rename into Downloads is impossible. | R3. |
| P9 | §4 Routes "Direct, same network" | Works whenever both devices reach the server (brokered LAN addresses); server-less LAN discovery (mDNS) is out of v1. | mDNS broadcasts the endpoint id on every LAN and needs Android multicast permissions. |
| P10 | §7 file states | Decide how a cancelled send appears (no state today). | Engine emits a terminal `Cancelled`; UI wording is not an engine decision. |
| P11 | CLAUDE.md / SPEC §3 "iroh is used only inside synk-core::net" | Add one exception: the server's relay module (e.g. `server/src/relay.rs`) imports `iroh-relay`. Task 8 did so: `server/src/relay.rs` imports `iroh-relay` and `iroh-base` (endpoint id type); the server's integration tests use `iroh` as a dev-dependency for real relay-only endpoints. | The relay must run in the server (SPEC §6); alternatively wrap it in a `synk-core::net` feature, which drags the engine into the server. |
| P12 | §11 | Record iroh 1.4.1 / iroh-relay 1.4.1, the crates in §1, and the spike findings (done in this task). | – |
| P13 | §7 file states | Decide how one failed file inside a send of several is shown (the engine reports `FileFailed` per file and ends the transfer `Failed` once the other files are saved), and whether "Paused" distinguishes a pause by the user from waiting for the network. | The engine reports `Paused(User)`, `Paused(Offline)`, `Paused(Error(code))`; wording is not an engine decision. |
