---
name: synk-server
description: Rules for the Synk Rust server (server/) - username registry, device-key login, presence, connection brokering, relay, push notifications, and the 24-hour held-file store. Use before adding or changing any server endpoint, table, background job, or storage behaviour.
---

# Synk server

The server does four jobs: knows who owns which username, helps two devices find each other, relays bytes when a direct path fails, and holds encrypted files for offline receivers for 24 hours. It never sees file contents or private keys.

## Responsibilities

| Area | Behaviour |
|---|---|
| Registry | `username → device public key`. Usernames are unique, case-insensitive, normalised once in `synk-proto`. One username per device key. |
| Login | Challenge–response: server sends a nonce, device signs it with its hardware-held key. No passwords. Sessions are short-lived tokens. |
| Contacts / invites | Stores add-edges and invite tokens (hashed, single use, expiring, cancellable). Two devices are connected only when both added each other or an invite was accepted; accepting connects both atomically. |
| Presence / brokering | Tells a connected contact whether the peer is reachable and passes the addressing info the engine needs. Never answers for non-contacts. |
| Relay | Forwards encrypted QUIC traffic when hole punching fails. Check the pinned iroh version's relay docs before changing relay code. |
| Hold store | Accepts encrypted chunks for an offline receiver, serves them on reconnect, deletes on delivery or at 24 hours. |
| Push | Wakes the receiver (APNs / FCM) when something is waiting. Payload contains no filenames or usernames beyond what the user settings allow. |

## Hold store rules

- The 24-hour clock starts when the upload **completes**. Incomplete uploads are deleted after 24 hours of inactivity.
- Deletion is enforced twice: a sweeper job, and an expiry check on every read. An expired object is never served even if the sweeper is behind.
- Delete immediately once the receiver confirms full verification.
- Uploads and downloads are resumable per chunk, using the same chunk indices as the engine (leaves grouped into 4 MiB segments); the server never receives plaintext chunk hashes. API and types: `docs/PROTOCOL.md` §7–§8 and `synk_proto::api`.
- Store ciphertext only. Metadata kept: sender key, receiver key, size, chunk count, timestamps. No filenames in plaintext.
- Quotas are enforced before accepting the first chunk: 5 GB per file and 20 GB held per sender by default, read from config, never hardcoded.
- Hold uploads are accepted only from a connected contact of the receiver.
- Hosting target is Vultr (one VM, S3-compatible object storage). Keep storage access behind the generic S3 API so the provider can change.

## Conventions

- Wire types come from `synk-proto`. Do not define request/response structs for the engine protocol in `server/`.
- Schema changes are forward-only SQL migrations checked into `server/migrations/`.
- Every endpoint: authenticated unless it is registration or the login challenge; rate limited; input size bounded.
- Username lookup must not allow enumeration at scale (rate limit by device key and IP).
- Structured logs. Never log keys, tokens, signatures, or chunk bytes. Usernames are logged only at debug level.
- Config from environment variables with a documented `.env.example`. No secrets in the repo.
- Background jobs (sweeper, push retries) are idempotent and safe to run on several instances.

## Testing

- Integration tests start the server against a real database and local object store (containers), then drive it with `synk-cli`.
- Required cases: duplicate username race, replayed login nonce, download after expiry, resume of a half-finished hold upload, quota exceeded, receiver confirms delivery twice.
- Expiry tests use an injectable clock; never `sleep` for real time.
