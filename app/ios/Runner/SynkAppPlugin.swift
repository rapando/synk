import Flutter
import UIKit

/// The iOS app's own native services on the `synk/ios_app` channel
/// (`lib/platform/ios_app.dart`). Registered by `AppDelegate` on the implicit
/// engine; gets scene callbacks through `addSceneDelegate`, so Flutter keeps
/// forwarding the same callbacks to every other plugin.
///
/// - Invite links and opened files: `synk://i/<token>` from a cold start (the scene's
///   connection options) or while running (`openURLContexts`) are queued
///   until Dart calls `takeEntries`, then pushed as `entry` calls. Dart routes
///   them with the same `routeEntry` the Android and macOS links use. A link
///   carries a bearer token: it is never logged. File URLs ("Copy to Synk" /
///   "Open in Synk", Info.plist `CFBundleDocumentTypes`) take the same queue as a
///   `files` entry after `SynkFiles.receiveOpened` made them durable.
/// - `setKeepAwake(bool)`: `isIdleTimerDisabled` while a transfer is active
///   (Dart decides from the engine's transfer state).
/// - `beginBackgroundTask` / `endBackgroundTask`: the grace period after the
///   app leaves the screen, in which Dart pauses the moving transfers cleanly
///   (checkpoint written by the engine's normal pause) before iOS suspends
///   the process. `beginBackgroundTask` answers the seconds left. When iOS
///   says time is up, `backgroundExpiring` is sent to Dart and the task is
///   ended at once (the expiration handler cannot wait for Dart).
///
/// Local Network: there is no API that tells whether the person allowed it.
/// The prompt appears the first time the engine's QUIC sockets send to a
/// device on the LAN (`NSLocalNetworkUsageDescription` in Info.plist; nothing
/// here suppresses it). If it is denied, iroh's LAN paths fail and the send
/// goes over the internet or the relay instead (Transfer details shows
/// Relayed). A Bonjour `NWBrowser` probe could guess "denied"
/// (`.waiting(.dns(kDNSServiceErr_PolicyDenied))`), but it reports the same
/// while the prompt is still open, the probe itself raises the prompt, and
/// Apple documents no stable signal (TN3179), so the app does not try.
final class SynkAppPlugin: NSObject, FlutterPlugin, FlutterSceneLifeCycleDelegate {
  private let channel: FlutterMethodChannel
  private var pendingEntries: [[String: Any]] = []
  private var dartListening = false
  private var backgroundTask: UIBackgroundTaskIdentifier = .invalid

  private init(channel: FlutterMethodChannel) {
    self.channel = channel
    super.init()
  }

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(
      name: "synk/ios_app", binaryMessenger: registrar.messenger())
    let instance = SynkAppPlugin(channel: channel)
    registrar.addMethodCallDelegate(instance, channel: channel)
    registrar.addSceneDelegate(instance)
  }

  func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "takeEntries":
      dartListening = true
      result(pendingEntries)
      pendingEntries = []
    case "setKeepAwake":
      UIApplication.shared.isIdleTimerDisabled = (call.arguments as? Bool) ?? false
      result(nil)
    case "beginBackgroundTask":
      result(beginBackgroundTask())
    case "endBackgroundTask":
      endBackgroundTask()
      result(nil)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: - Background time

  /// Starts the background task (once) and answers the seconds iOS still
  /// gives the app, or nil when iOS gave none.
  private func beginBackgroundTask() -> Double? {
    if backgroundTask == .invalid {
      backgroundTask = UIApplication.shared.beginBackgroundTask(withName: "Synk pause") {
        [weak self] in
        guard let self else { return }
        // Best effort: Dart pauses at once if it has not yet. The task must
        // end before this handler returns, or iOS ends the app.
        self.channel.invokeMethod("backgroundExpiring", arguments: nil)
        self.endBackgroundTask()
      }
      if backgroundTask == .invalid { return nil }
    }
    let left = UIApplication.shared.backgroundTimeRemaining
    // Still in front: iOS reports "unlimited" (DBL_MAX).
    return left > 3600 ? 3600 : left
  }

  private func endBackgroundTask() {
    guard backgroundTask != .invalid else { return }
    let task = backgroundTask
    backgroundTask = .invalid
    UIApplication.shared.endBackgroundTask(task)
  }

  func sceneWillEnterForeground(_ scene: UIScene) {
    // Dart ends it too when it sees `resumed`; this covers a slow isolate.
    endBackgroundTask()
  }

  // MARK: - Invite links

  func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions?
  ) -> Bool {
    receive(Array(connectionOptions?.urlContexts ?? []).map { $0.url })
    // Not "handled": other plugins still see the connection options.
    return false
  }

  func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) -> Bool {
    receive(URLContexts.map { $0.url })
    // Handled here: `synk:` links and files are both ours.
    return !URLContexts.isEmpty
  }

  /// `synk:` links go to the invite flow; file URLs ("Copy to Synk" / "Open in Synk") are
  /// made durable by `SynkFiles.receiveOpened` and arrive in Dart as one `files` entry, the
  /// same entry Android's "Send with Synk" produces (Dart asks who to send to). Anything
  /// else is ignored.
  private func receive(_ urls: [URL]) {
    var files: [URL] = []
    for url in urls {
      if url.scheme?.lowercased() == "synk" {
        deliver(["type": "invite", "link": url.absoluteString])
      } else if url.isFileURL {
        files.append(url)
      }
    }
    if files.isEmpty { return }
    SynkFiles.shared.receiveOpened(files) { [weak self] picked in
      if picked.isEmpty { return }
      self?.deliver(["type": "files", "files": picked])
    }
  }

  /// Forwards an entry to Dart, or queues it until Dart calls `takeEntries` (cold start).
  private func deliver(_ entry: [String: Any]) {
    if dartListening {
      channel.invokeMethod("entry", arguments: entry)
    } else {
      pendingEntries.append(entry)
    }
  }
}
