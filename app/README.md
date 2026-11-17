# Synk app

Flutter UI for Synk (macOS arm64, Android; iOS as local builds, see "iOS limits").
The Rust engine is linked through `crates/synk-ffi` via flutter_rust_bridge; `rust_builder/` is cargokit build glue.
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

## iOS limits

iOS builds are local only: `make ios` builds a release and installs it on a connected
iPhone, signed with a free Apple ID (`make doctor` checks the toolchain).

- **7-day builds.** A free Apple ID signs a build for 7 days; after that the app no
  longer opens. Re-run `make ios`.
- **No push.** Held files are downloaded when the app opens, or while it is open;
  never while it is closed or in the background.
- **No https invite links.** `https://` invite links open the browser, not the app;
  `synk://` links work.
- **Share sheet: files yes, Photos no.** Synk appears in the share sheet's app row as
  "Copy to Synk" for files from Files, Mail, Safari downloads, WhatsApp documents and the
  like (Synk declares document types; it never becomes the default opener). Pick who to
  send to, then the files wait in that chat's tray. Synk does not appear in the Photos
  share sheet: that needs a Share extension with an App Group, which a free Apple ID does
  not allow. From Photos, use the attach button > Photos and videos inside Synk.
- **Local Network permission.** Same-Wi-Fi Direct needs it (iOS asks on first use).
  If it is denied, Synk cannot tell: transfers with a device on the same Wi-Fi show
  as Relayed. Turn it on in Settings > Privacy & Security > Local Network.
- **Use release builds.** A debug Flutter build cannot be launched from the home
  screen; `make ios` and `make ios-run` build release.
- **Signing.** The Apple team id comes from the git-ignored
  `app/ios/Flutter/Local.xcconfig` (copy `Local.xcconfig.example`, or run
  `make ios IOS_TEAM=<team id>`). The bundle id is set in the Xcode project
  (`ios/Runner.xcodeproj`).
