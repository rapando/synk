---
name: synk-ui
description: Synk's Flutter UI rules - design tokens, the decluttered screen set, component inventory, user-facing wording, and Flutter code conventions for app/. Use before building or reviewing any screen, widget, theme, or copy in the Flutter app, or when translating a Stitch design from designs/ into Flutter.
---

# Synk UI

The Stitch designs in `designs/` set the visual style. They are too crowded, so these rules override them wherever they conflict. Tokens come from `designs/synk_protocol/DESIGN.md`.

## Declutter rules

1. **One status line per file.** A file bubble shows name, size, and one line of state. Speed, route, chunks, and compression appear only in the transfer-details sheet.
2. **Plain words.** Use exactly: Direct, Relayed, Offline (connection); Sending, Receiving, Paused, Held · N h left, Delivered, Saved, Expired, Failed, Cancelled (file). Never show: mesh, daemon, swarm, chunk hashes, version badges, latency.
3. **Three tabs:** Chats, Transfers, You. No Feeds, Swarms, or Devices tabs in v1.
4. **Few boxes.** Lists are plain rows separated by spacing. Only chat bubbles, sheets, and inputs get a filled surface. No card inside a card.
5. **Colour is state.** Cyan = the thing in motion or the single primary action on a screen. Emerald = delivered/verified. Amber = waiting, held, paused. Rose = failed. Everything else is neutral.
6. **One primary action per screen.**
7. A progress bar appears only while a file is moving or paused.

## Screens (v1)

| Screen | Contents |
|---|---|
| Set up | Username field with live availability, one button that triggers native unlock. No QR pairing. |
| Chats | "My devices" pinned on top, "People" below. Row = name, last file + state, time. Plus button adds a person. |
| Add a person | Username field with Add; "Share invite link" (single use, expiring); Waiting list of one-sided adds with Cancel. No requests from strangers. |
| Receive from anyone | Mac app only. Entry row on Add a person opens a sheet: QR code, link, 15-minute countdown, **Copy link** (the one primary action), Stop (text), "Use this only on a network you trust." No Wi-Fi: only "Connect to Wi-Fi to receive from anyone" and no link. Ended: "This link has expired" and New link. |
| Guest approval | Sheet "Allow these files?" that cannot be dismissed without an answer and shows only while the app is unlocked: "Says it is" (the guest's own claim), Address, Files (count · size), up to five names, **Allow** (primary), Decline. Never a notification with file names. |
| Guest conversation | A "Guest" row under People, line "Not verified · file · state", never matched to a contact; header "Guest" and "Not verified · Direct"; normal file bubbles; no composer, pause, cancel or send again; newest 10 of this run. |
| Invite confirmation | Opened from an invite link: "Connect with @name?" with Connect / Not now, and a "This is my device" switch. |
| Conversation | Header with username and one-word route. File bubbles, each with an optional short note under the file. Composer: attach, "Add a note" once files are picked, send. No text-only messages. Connection-lost banner when offline. |
| Transfer details | Bottom sheet (right-hand panel on desktop): percent, bytes, speed, time left, route, compression, verified parts, Pause/Cancel. |
| Transfers | Active (with total speed), Waiting, Done today. Single Pause all / Resume all control. |
| You | Username + QR code, saved devices, settings: mobile data, compression, save location. |
| Desktop | Two columns: chat list left, conversation right, drag-and-drop to send. No tab bar: the sidebar's bottom holds two rows, a Transfers summary ("2 active · 94 MB/s", opens Transfers in the right pane) and a You row (avatar + @username, opens You in the right pane). |

Album wording: "Album", "Albums", "New album", "Add to album", "Album: <name>", "Pin", "Unpin", "Pinned", "You can pin up to 2 albums", "Leave album", "Delete for everyone", "Add files". Albums sit under "Albums" in Chats (pinned ones, max 2, next to "My devices"); the Album screen is one flat list of files sorted by name, each with "from @name · state".

Guest receive wording: "Receive from anyone", "Copy link", "Stop", "Allow", "Decline", "Guest", "Not verified", "Connect to Wi-Fi to receive from anyone", "Use this only on a network you trust." Words such as token, key, subnet, HTTP or port never appear on screen.

Dark theme only in v1. Files over 100 MB on mobile data ask once per send ("Send now" / "Wait for Wi-Fi"). The approved mockups are in the review artifact linked from SPEC §7.

## Tokens

Define once in `app/lib/theme/` and reference by name; no literal colours, sizes, or font names in widgets. The values in `app/lib/theme/tokens.dart` are taken from the approved mockups (`docs/design/review-mockups.html`) and win over the list below where they differ.

- Surfaces: canvas `#0B0F17`, surface-1 `#131B2E`, surface-2 `#1E293B`, divider `#334155`
- Signal: cyan `#06B6D4`, blue `#3B82F6`, emerald `#10B981`, amber `#F59E0B`, rose `#F43F5E`
- Text: high `#F8FAFC`, muted `#64748B`–`#94A3B8` (check contrast ≥ 4.5:1 for body text)
- Type: Inter for interface text; JetBrains Mono with tabular figures for sizes, speeds, percentages, usernames
- Spacing: 4 px base; 16 px screen gutter; radius 8 (default), 16 (sheets), full (pills, buttons)
- No drop shadows. Depth comes from surface tone and 1 px borders at ~7% white.

## Flutter conventions

- The UI never does transfer logic. It calls the generated `synk-ffi` bindings and renders the event stream. See the `flutter-rust-bridge` skill.
- State: one approach across the app (Riverpod). Transfer state is derived from engine events, never duplicated by hand.
- Widgets are small and const where possible. A screen file composes named components; shared components live in `app/lib/components/`.
- Progress updates must not rebuild the whole list; scope rebuilds to the one bubble/row.
- Layout adapts by width: < 720 px bottom tabs; ≥ 720 px two-column desktop layout. Same components in both.
- Every tappable target ≥ 44 px. Every icon-only button has a semantic label. Honour reduced-motion.
- All strings go through localisation (`app/lib/l10n/`), even while English is the only language.
- Golden tests for each screen in its key states (empty, active, paused, held, expired, offline).

## When translating a Stitch screen

Open the matching `designs/<name>/screen.png` and `code.html` for spacing and type reference, then apply the declutter rules. List what you removed in the PR description.
