# Synk app

Flutter UI for Synk (macOS arm64, Android). The Rust engine is linked through
`crates/synk-ffi` via flutter_rust_bridge; `rust_builder/` is cargokit build glue.
Use the `justfile` at the repo root (`just check`, `just codegen`, `just run-macos`).

## Push (held-file wake-up, Android)

The app builds and runs without Firebase: push is then off, and a held file is fetched
when Synk next runs (or at once if it is already running). To turn push on:

1. In the Firebase console, create a project (free plan) and add an Android app with
   package `dev.synk.synk`. Download `google-services.json`.
2. Put it at `app/android/app/google-services.json`. It is git-ignored: never commit
   it. The Gradle build applies the Google Services plugin only when the file exists.
3. Rebuild (`just build-android`). On start the app sends its FCM token to the server
   (`PUT /v1/push-token`); the server needs `SYNK_FCM_PROJECT_ID` and
   `SYNK_FCM_CREDENTIALS_PATH` for the same project (`deploy/RUNBOOK.md` §5a).

The push is a data message `{"t":"hold"}` only; it shows nothing itself. It starts the
engine headless, the link lists the held files, and the download's transfer notification
appears. macOS has no push: it fetches held files over its own connection while it runs
in the menu bar, and reconnects at once after waking from sleep.
