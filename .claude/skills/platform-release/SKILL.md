---
name: platform-release
description: Platform integration and release rules for Synk on Android, iOS, and macOS - background transfers, push wake-ups, file access and share-sheet entry points, permissions, signing, and store or direct distribution. Use when touching native platform code or project config (Gradle, Xcode, entitlements, manifests), when a transfer misbehaves in the background, or when preparing a build for testers or stores.
---

# Platform integration and release

The engine is the same everywhere; what differs is how long each OS lets it run and how it reaches files. Verify API names and limits against current Apple and Android documentation for the SDK versions the project targets before coding; these rules change between OS releases.

## Background transfers

| Platform | Approach | Limit to design for |
|---|---|---|
| Android | Foreground service with a persistent notification showing progress and Pause. Declare the correct foreground-service type and permissions for the target SDK. | Doze and vendor battery savers can still kill it. Resume must cover that. |
| iOS | Finish in-flight work with a background task on suspend; use push to wake for held files; use the system background transfer mechanism for server (hold-store) uploads and downloads where it fits. | Peer-to-peer QUIC cannot run for long in the background. Large direct transfers will pause when the app is closed. The UI must say "Paused · open Synk to continue", never fail silently. |
| macOS | App keeps running with a menu-bar item when the window is closed. | Prevent App Nap during active transfers. |

Rule: when the OS stops us, the transfer becomes Paused with durable resume state. It never becomes Failed because of backgrounding.

## Push

- FCM on Android, APNs on iOS/macOS. Token registration goes to the server with the device session.
- Payloads carry a wake signal and an opaque id only. The app fetches details after waking.
- Notification text respects a "hide names in notifications" setting.

## Files

- **Sending:** system picker, drag-and-drop on desktop, and a share-sheet target ("Send with Synk") on all three platforms. Pass handles/paths to the engine; do not copy large files into app storage first unless the platform forces it (then stream the copy and show it as part of progress).
- **Receiving:** default to a visible location (Downloads/Synk on Android and macOS; the Files app container on iOS). Media can optionally be added to the gallery. Use security-scoped bookmarks on macOS/iOS for user-chosen folders.
- Ask for each permission at the moment it is needed, with one sentence of reason. Request the narrowest scope the OS offers.

## Local network

iOS and macOS require a local-network usage description (and declared service types if discovery uses Bonjour). Android needs the relevant nearby/Wi-Fi permissions for the target SDK. Direct-on-LAN must degrade to internet/relay when the permission is denied.

## Current scope (v1)

macOS arm64 and Android only, installed directly on the owner's devices. There are no Play Store or Apple Developer accounts: Android ships as a self-signed release APK; the Mac app is built and run locally (ad-hoc or free Apple ID signing). APNs is therefore unavailable; the Mac app learns about held files over its own connection while running in the menu bar. iOS and store rules below apply only when those accounts exist.

## Signing and distribution

- Never commit keystores, certificates, provisioning profiles, or API keys. Signing material comes from CI secrets or the user's keychain.
- Never upload to a store, TestFlight, or a public URL without the user explicitly asking in that moment.
- Android: release builds signed with the upload key; app bundle for Play, universal APK for direct testing.
- iOS: automatic signing for development; distribution via TestFlight.
- macOS: Developer ID signed, hardened runtime, notarised, stapled; the Rust library is signed as part of the bundle. (Mac App Store vs direct download is an open product question; it changes sandbox entitlements.)
- Version = `major.minor.patch+build`. One source of truth: `.release-please-manifest.json`, set by release-please from Conventional Commits and copied into `app/pubspec.yaml` and the root `Cargo.toml`; CI passes `--build-name`/`--build-number` (see `docs/RELEASING.md`). The engine reports its own protocol version separately.

## Release checklist

1. All three platforms build from a clean checkout in CI.
2. Engine and server test suites pass; `network-testing` profiles show no regression.
3. On real devices: onboarding with biometrics, send and receive both directions, background the app mid-transfer, kill the app mid-transfer, airplane-mode toggle, receive while offline then reconnect.
4. Protocol compatibility: new build ↔ previous released build can transfer both ways.
5. Privacy manifests / data-safety forms match what the app actually collects.
