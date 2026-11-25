---
name: device-identity
description: Synk's identity and security model - hardware-backed device keys, native biometric/passcode unlock on Android, iOS, and macOS, username registration, saved devices, contact approval, and end-to-end encryption expectations. Use when working on onboarding, login, key storage, app lock, trust between devices, or when reviewing any change for security impact.
---

# Device identity and security

One device = one key pair = one username. There are no passwords and no multi-device accounts.

## Model

- **Device key:** generated on first launch inside secure hardware and marked non-exportable.
  - iOS / macOS: Secure Enclave key in the Keychain, access control requiring user presence (biometry or device passcode).
  - Android: Android Keystore key, StrongBox when available, user authentication required; unlock via BiometricPrompt with device-credential fallback.
- **Registration:** device sends username + public key; proves possession by signing a server nonce. Server stores `username → public key`.
- **Login:** challenge–response each session, signed by the certified transport key (no prompt, so it works in the background). The hardware device key, gated by native unlock, signs registration and certificate rotation. Details: `docs/PROTOCOL.md` §3.
- **App lock:** the app asks for native unlock on open (and after a timeout in background). Transfers already running in the background continue while locked.
- **Transport identity:** if the secure-hardware key type cannot be used directly as the engine's network identity, the hardware key signs a certificate for a separate transport key that is stored encrypted at rest. Document the chain in `docs/` and never let the transport key outlive a hardware-key reset.
- **Contacts:** only connected contacts can send to each other or see each other's presence. A connection is made by mutual add (both sides add the other's username) or by an invite link (single use, expiring, cancellable; accepting it connects both sides at once). A one-sided add reveals nothing to the other person unless SPEC §5 says otherwise. Pin each contact's public key at connection time. If a username later presents a different key, block transfers and show a clear warning.
- **Invite tokens:** high-entropy, stored hashed on the server, never logged, never reusable. Treat the link as a bearer secret.
- **Saved devices ("my devices"):** a contact marked as mine on both devices. The pin is to the *public key*, not the username string.
- **Recover username (admin-approved):** a wiped device (hardware key gone) asks the server for its username; the administrator compares the device fingerprint stored at registration with the new one in the dashboard and approves or rejects, and an approval moves the username to the new device key (the same `devices` row, so contacts and invites stay; contacts then see the key-change warning and re-add). There is no automatic or self-service recovery, and keys are never exported or backed up. The server still releases usernames after 90 days without login. Details: `docs/PROTOCOL.md` §3.3 "Recover username".

## Encryption

- Peer traffic is encrypted and authenticated by QUIC/TLS bound to the pinned device keys.
- Held files are always encrypted on the sender for the receiver's key before upload. The server stores ciphertext only; filenames and notes are inside the ciphertext.
- Use well-reviewed crates and platform APIs only. No hand-written cryptographic primitives. Any new construction needs a short written rationale in `docs/` and a pass by the `security-reviewer` agent.

## Rules

- Private keys, session tokens, nonces, and signatures never appear in logs, crash reports, analytics, or error strings.
- Owner decision (2026-11-13): adding or changing a fingerprint or face must NOT reset identity. Create the device key so biometric enrolment changes do not invalidate it (Android: `setInvalidatedByBiometricEnrollment(false)`; Apple: user-presence access control, not current-biometry-set). Still handle the "key permanently invalidated" error (e.g. device credential removed) with a clear re-registration path, not a crash.
- Fall back to device passcode when biometrics are unavailable; never fall back to an app-defined PIN.
- Received files are untrusted input: sanitise filenames (no path separators, no `..`, length limits, reserved names), never auto-open, never execute.
- Enforce quotas and rate limits on anything a stranger can trigger (registration, lookup, adds, invite acceptance).
- Do not add export or backup of the device key; recovery is only the administrator-approved username recovery above.
- macOS without a paid developer team may not allow Secure Enclave keys; the approved fallback is a Keychain key gated by Touch ID or password. Record which path is in use in SPEC §11.

## Platform notes

- Native code for key handling lives in a small platform plugin under `app/` (Swift for iOS/macOS, Kotlin for Android) with one shared Dart interface. Keep it minimal and test on real hardware; simulators do not have a Secure Enclave or StrongBox.
- Verify current platform API names and behaviours against Apple and Android documentation for the SDK versions the project targets before writing them.
