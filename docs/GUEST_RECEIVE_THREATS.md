# Guest receive: threat model

Date: 2026-11-25. Covers the design in SPEC §4 "Guest receive" and PROTOCOL §13. Nothing here is built yet. Update this file when the design or a decision changes.

**Who and what we protect**

- The receiving device owner: their disk, their Wi-Fi neighbours' access to it, and what they see in the app.
- The guest's files in transit: names and contents.
- The rest of Synk: the guest feature must not weaken identity, contacts or the server's "never sees plaintext or private keys" rule.

**Actors**

| Actor | Can do |
|---|---|
| Guest | Opens the link, sends any bytes they like, claims any names and sizes. Not verified. |
| Other device on the same network | Scans for open ports, connects, sniffs Wi-Fi traffic if the network allows. |
| On-path device on the network | Can alter plain HTTP traffic (for example by ARP spoofing on a network without client isolation). |
| Someone who gets the link | Same as the guest, until the window closes or the owner stops it. |
| A web page open on another device on the network | Can make the browser send requests to the listener's address. |
| Out of scope | Malware on the receiving device or the phone, a compromised router, someone who can already read the owner's screen. |

## Threats

| # | Threat | Mitigation | Residual risk |
|---|---|---|---|
| T1 | **Link leaks** (shown on screen, copied to a chat, photographed QR). A stranger on the network can send files. | 15-minute window; same-subnet check; every batch needs Allow; Stop ends the link; at most 3 waiting batches so the prompt cannot be flooded. | A holder can still make the owner see prompts for 15 minutes. |
| T2 | **Port scanning and guessing** from other devices on the network. | Random port; listener exists only while a link is live; 128-bit token compared in constant time; every failure returns the identical `ended` answer; connection and rate limits. | The open port is visible to a scanner while a link is live. |
| T3 | **Page tampered in transit** (plain HTTP). An on-path device rewrites `guest.js` to read the key from the fragment, or to send the guest's files elsewhere. | The key is not in the HTTP request, so passive sniffing cannot decrypt. Link shown by QR code or in person. Both screens say to use it only on a trusted network. (A content security policy does not help here: the attacker rewrites it too.) | **Not solved by this design.** An active on-path attacker can defeat it. The fix is HTTPS with a certificate the browser trusts. Open decision (PROTOCOL §13.8, task 0.6). |
| T4 | **Passive sniffing** on the Wi-Fi. | Names and contents are sealed with a key from the fragment. Every request and answer carries a keyed check, so a listener, who can see the token and batch id, cannot cancel, fail or forge a transfer. | Sizes, timing, chunk counts and the page itself are visible. |
| T5 | **Hostile file names and types** (`../../x`, reserved or very long names, look-alike Unicode, an executable named like a photo). | Sanitise with `names.rs`; never use a guest path; unique names; saved only inside the Synk folder; random temporary names with no-follow flags; the macOS quarantine attribute set explicitly on every saved file so Gatekeeper checks downloaded programs; the Allow prompt shows count, size, cleaned names and the sender's address, never opens anything. | The owner can still open a harmful file they chose to allow. |
| T6 | **False sizes, endless streams, disk filling.** | Declared sizes enforced chunk by chunk; per-file size, per-batch file count and per-link received-byte caps (declared sizes alone do not count); free space checked before Allow and during writes; body size limits. | A guest can use the allowed space within the caps. |
| T7 | **Connection exhaustion and slow requests.** | Connection cap, header and idle timeouts, one chunk in flight per file, chunk body cap of `24 + chunk + 16` bytes (about 4 MiB by default, at most 16 MiB + 40; the receiver chooses the chunk size), so memory in request bodies is bounded by 16 connections times that. | The listener can be made busy for the link's lifetime. |
| T8 | **Tampered or corrupted chunks.** | Authentication tag per chunk; whole-file BLAKE3 check before rename; partial data removed on failure. | None for corruption. A guest can send a bad file deliberately; the file simply fails. |
| T9 | **Nonce reuse** (repeating a batch id under one key). | A `batch_id` is accepted once per link; random 192-bit nonce per chunk (XChaCha20-Poly1305); a retry resends the sealed bytes it already made. | None expected. |
| T10 | **Guest pretends to be a contact.** | Shown only as "Guest · Not verified"; never matched to a username; the device label from the manifest is shown as the guest's own claim, never as a name in People. | A guest can still pick a misleading file name. |
| T11 | **Owner approves by mistake.** | Allow shows count, total size and the first names; Decline is one tap; files are saved only after Allow. | Human error. |
| T12 | **Secrets in logs, history, or clipboard.** | Token and key never logged (tests in Phase 1). The page removes the key from the address bar and history. Copy link places the full link on the clipboard, which the owner must treat as secret for 15 minutes. | The clipboard and browser history keep the token until the window ends. |
| T13 | **Listener reachable on the wrong network** (VPN, public interface, Wi-Fi with many users). | Bind one private IPv4 interface address; never VPN, tunnel, virtual, sharing or carrier-grade interfaces; refuse to start with only a public address; same-subnet check per connection; the listener closes when the window ends and nothing is in flight. | On a large shared network, "same subnet" can include many strangers. The window and Allow are the guard. |
| T14 | **Cross-site requests and DNS rebinding** from other pages in the owner's or guest's browser. | `Host` and `Origin` checks; token required; no cookies; no permissive CORS. | None expected. |
| T15 | **Server involvement.** | The server is not contacted: no hold, no relay, no report. | None. |

## Decisions that change this table

- **HTTP or HTTPS (T3):** decided in task 0.6 from the spike results and the owner's answer.
- **Allow per batch or per link (T1, T11):** this draft asks per batch.
- **Ethernet counts as the same network (T13).**

## Not covered yet

- Behaviour on an iPhone in Low Data Mode, or with a VPN on: found by the real-device tests (task 4.1).
- Local network permission prompts on iOS: found by the spike (task 0.3).

## Design review (2026-11-25)

A read-only `security-reviewer` pass over SPEC §4 "Guest receive", PROTOCOL §13 and this file. No critical findings. The drafts were changed to answer it; none of it is built or re-reviewed yet.

| # | Severity | Finding | Change made |
|---|---|---|---|
| 1 | High | The token and batch id are visible on plain HTTP, so a listener could cancel batches or fail files with garbage chunks. | Keyed check on every request (PROTOCOL §13.4), failure is retryable and changes no state; the T4 text was corrected. |
| 2 | High | Status answers were unauthenticated, so Delivered could be forged on the guest page. | Answers carry a keyed check; `saved` names the file root. |
| 3 | High | A retry after a page fault could re-seal different data under one nonce. | XChaCha20-Poly1305 with a random nonce per message; retries resend the sealed bytes. The construction still needs its own review before it is built. |
| 4 | High | T3 overstated the CSP, and the HTTP weakness is the root risk of the design. | CSP claim removed; "use only on a network you trust" shown on both screens; HTTPS decision (task 0.6) still gates shipping; key custody rule written for any certificate route. **Still open.** |
| 5 | Medium | "Local subnets" includes VPN, virtual and shared interfaces. | One chosen private IPv4 interface; excluded interface kinds listed; test-only loopback is a build option. |
| 6 | Medium | Only a connection cap, and the token was checked before rate limiting. | Subnet and `Host` first, then per-address lockout, then the token; per-address connection cap; shorter timeouts. |
| 7 | Medium | SPEC and PROTOCOL disagreed (manifest, window start, resume after reload, limits). | Aligned; a reloaded page starts again; link cap counts received bytes. |
| 8 | Medium | Temporary-name collisions, unsafe names in the prompt, quarantine not set automatically. | Random create-new temporary names, cleaned names and sender address in the prompt, explicit quarantine attribute. |
| 9 | Medium | `finish` hashed up to 2 GiB inside one request. | `finish` answers at once; the page polls; zero-byte and size-on-disk rules added. |
| 10 | Medium | Allow while the app is locked; names in notifications. | Allow needs an unlocked app; notifications never carry names. |
| Low | Low | CSP gaps, `Origin: null`, listener lifetime, waiting-batch timeout, logging of the token path, WebAssembly supply chain. | Added to §13.1, §13.3, §13.7; the worker task (3.4) now names pinned, audited crates, a reproducible build and `cargo audit`. |
