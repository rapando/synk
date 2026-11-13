---
name: transfer-engine
description: Rules for Synk's Rust transfer engine (crates/synk-core, synk-proto, synk-cli) - iroh/QUIC connections, chunking, BLAKE3 verification, resume, compression, route selection. Use before writing or reviewing any code that moves file bytes, changes resume state, or affects transfer speed.
---

# Transfer engine

The protocol is fixed in `docs/PROTOCOL.md` (decisions D1–D13: iroh 1.4.1 behind `synk-core::net`, own BLAKE3 leaf tree with 256 KiB leaves, no iroh-blobs, CBOR control frames). Implement that document; if it is wrong, change it in the same change.

The engine is a Rust library with no UI and no platform code. Everything a client can do, `synk-cli` can do too; build and prove features there first.

## Before writing code

- iroh's API changes between releases. Read the pinned version in `Cargo.lock` and check that version's docs (docs.rs) or source in `~/.cargo/registry` before using any iroh or iroh-blobs type. Do not write iroh calls from memory.
- All iroh usage sits behind our own traits in `synk-core::net`. No other module, and no other crate, imports iroh directly. An upgrade must touch one module.

## Invariants

1. **Byte-identical delivery.** The receiver verifies every chunk against the BLAKE3 hash tree and the whole file against the root hash before marking it Delivered.
2. **Resume from the last verified chunk.** Never re-send verified bytes. Never trust unverified bytes on disk after a crash.
3. **Resume state is durable.** Written to disk (atomic write + rename, or a transactional store) before progress is reported. It must survive process kill and reboot, on sender and receiver.
4. **Partial files are never visible as finished files.** Write to `<name>.synkpart`, rename on full verification.
5. **Bounded memory.** Stream; never load a file into memory. Memory use must not grow with file size.
6. **Cancel is clean.** Cancelling removes partial data and resume state on both sides.

## Routes

Try in order, and upgrade mid-transfer when a better route appears:

1. Direct on the same network
2. Direct over the internet (hole punched)
3. Relayed through the Synk relay
4. Held on the server (receiver offline; see the `synk-server` skill)

Expose the current route to the UI as one of `Direct | Relayed | Held | Offline`. Nothing more detailed leaves the engine except through the transfer-details API.

## Speed rules

- **Compression:** zstd per chunk, decided per file by sampling the first chunks. Skip when the sample shrinks less than ~5% or the type is already compressed (video, JPEG, zip, etc.). Hashes are over the *uncompressed* bytes so resume and verification do not depend on the compression choice.
- **Parallelism:** multiple QUIC streams per file. Stream count and chunk size adapt to measured loss and round-trip time; define the policy in one module with unit tests over synthetic measurements.
- **Network change:** rely on QUIC connection migration; if the connection dies, reconnect and resume without user action.
- **Small files:** batch many small files into one session; per-file handshakes dominate otherwise.

Any change justified by speed needs before/after numbers from the `network-testing` skill's profiles. No numbers, no merge.

## Code conventions

- Async with tokio. No blocking file I/O on the runtime; use `spawn_blocking` or async file APIs.
- Errors: `thiserror` enums in libraries, `anyhow` only in `synk-cli`. Every error that reaches the UI maps to a user-facing state (Paused, Failed with retry, Expired).
- No `unwrap`/`expect` outside tests. No `unsafe` without a comment stating the invariant.
- Progress is an event stream (`TransferEvent`), throttled to ≤10 events/second per transfer.
- Wire types live in `synk-proto` and carry a protocol version. Adding a field must stay backward compatible.

## Testing

- Unit tests for chunk maths, resume state, and the adaptive policy.
- Integration tests run two in-process endpoints and inject faults: drop the connection at random offsets, kill and restart a side, corrupt a chunk on disk. Each must end with a byte-identical file.
- Property test: for random file sizes (0 bytes, 1 byte, chunk boundary ±1, multi-GB sparse) and random interruption points, the result is identical.
