import Cocoa
import FlutterMacOS

class MainFlutterWindow: NSWindow {
  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    self.contentViewController = flutterViewController
    // Room for the sidebar, a conversation and the Transfer details panel side by side.
    self.contentMinSize = NSSize(width: 1000, height: 680)
    self.setContentSize(NSSize(width: 1180, height: 780))
    self.center()
    // Closing only hides the window: the Flutter engine (and with it the menu-bar status,
    // Pause all, App Nap handling) keeps running.
    self.isReleasedWhenClosed = false

    RegisterGeneratedPlugins(registry: flutterViewController)
    FileActionsChannel.register(
      messenger: flutterViewController.engine.binaryMessenger)
    SynkPlatformChannel.shared.register(
      messenger: flutterViewController.engine.binaryMessenger, window: self)

    super.awakeFromNib()
  }
}

/// `synk/file_actions`: "Show in folder" for a received file (lib/platform/file_actions.dart).
enum FileActionsChannel {
  static func register(messenger: FlutterBinaryMessenger) {
    let channel = FlutterMethodChannel(name: "synk/file_actions", binaryMessenger: messenger)
    channel.setMethodCallHandler { call, result in
      switch call.method {
      case "reveal":
        guard let args = call.arguments as? [String: Any],
          let path = args["path"] as? String, !path.isEmpty
        else {
          result(FlutterError(code: "bad_arguments", message: "path missing", details: nil))
          return
        }
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
        result(nil)
      default:
        result(FlutterMethodNotImplemented)
      }
    }
  }
}

/// `synk/platform` on macOS (lib/platform/synk_platform.dart):
///
/// - invite links from `application(_:open:)`, queued until Dart takes them;
/// - the menu-bar item ("2 active · 94 MB/s", Open Synk / Pause all / Quit), which keeps the
///   app reachable while the window is closed;
/// - App Nap: a `ProcessInfo.beginActivity(.userInitiated)` while sends move;
/// - security-scoped bookmarks: for files being sent (so a send resumes after a restart,
///   PROTOCOL §11 R4) and for a chosen save folder;
/// - the real `~/Downloads` (the sandbox container has only a link to it);
/// - wake from sleep (task 18): `NSWorkspace.didWakeNotification` → the `wake` command, so
///   the engine reconnects at once and lists held files (the Mac has no push; it learns
///   about held files over its own connection while it runs in the menu bar).
final class SynkPlatformChannel: NSObject {
  static let shared = SynkPlatformChannel()

  private var channel: FlutterMethodChannel?
  private weak var window: NSWindow?
  private var pending: [[String: Any]] = []
  private var dartReady = false

  private var statusItem: NSStatusItem?
  private var pauseItem: NSMenuItem?
  private var openItem: NSMenuItem?
  private var quitItem: NSMenuItem?
  private var activity: NSObjectProtocol?

  /// Security-scoped URLs this run is accessing (never stopped before quitting: the
  /// engine may read them at any time).
  private var accessed: [String: URL] = [:]

  func register(messenger: FlutterBinaryMessenger, window: NSWindow) {
    self.window = window
    let channel = FlutterMethodChannel(name: "synk/platform", binaryMessenger: messenger)
    channel.setMethodCallHandler { [weak self] call, result in
      self?.handle(call, result: result) ?? result(FlutterMethodNotImplemented)
    }
    self.channel = channel
    if wakeObserver == nil {
      wakeObserver = NSWorkspace.shared.notificationCenter.addObserver(
        forName: NSWorkspace.didWakeNotification, object: nil, queue: .main
      ) { [weak self] _ in
        self?.command("wake")
      }
    }
  }

  private var wakeObserver: NSObjectProtocol?

  // MARK: entries and commands

  func deliver(_ entry: [String: Any]) {
    if dartReady, let channel = channel {
      channel.invokeMethod("entry", arguments: entry)
    } else {
      pending.append(entry)
    }
  }

  private func command(_ name: String) {
    channel?.invokeMethod("command", arguments: name)
  }

  func showWindow() {
    guard let window = window else { return }
    window.makeKeyAndOrderFront(nil)
    NSApp.activate(ignoringOtherApps: true)
  }

  private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let args = call.arguments as? [String: Any] ?? [:]
    switch call.method {
    case "takeEntries":
      dartReady = true
      let list = pending
      pending.removeAll()
      result(list)
    case "setBackground":
      applyBackground(args)
      result(nil)
    case "downloadsDir":
      result(realHome().map { "\($0)/Downloads" })
    case "bookmark":
      guard let path = args["path"] as? String, !path.isEmpty else {
        result(nil)
        return
      }
      result(bookmark(path: path, readOnly: true))
    case "resolveBookmark":
      guard let b64 = args["bookmark"] as? String else {
        result(nil)
        return
      }
      result(resolve(bookmark: b64))
    case "chooseFolder":
      chooseFolder(result: result)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: menu bar and App Nap

  func installStatusItem() {
    guard statusItem == nil else { return }
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    if let button = item.button {
      // The Synk mark as an 18 pt template image (assets/brand/synk-mark-mono.svg,
      // rendered by scripts/brand/render-icons.sh); macOS tints it for the menu bar.
      let image = NSImage(named: "StatusBarIcon")
      image?.size = NSSize(width: 18, height: 18)
      image?.isTemplate = true
      image?.accessibilityDescription = "Synk"
      button.image = image
      button.imagePosition = .imageLeading
    }
    let menu = NSMenu()
    let open = NSMenuItem(title: "Open Synk", action: #selector(openApp), keyEquivalent: "")
    open.target = self
    let pause = NSMenuItem(title: "Pause all", action: #selector(pauseAll), keyEquivalent: "")
    pause.target = self
    pause.isEnabled = false
    let quit = NSMenuItem(title: "Quit", action: #selector(quitApp), keyEquivalent: "q")
    quit.target = self
    menu.autoenablesItems = false
    menu.addItem(open)
    menu.addItem(pause)
    menu.addItem(.separator())
    menu.addItem(quit)
    item.menu = menu
    statusItem = item
    openItem = open
    pauseItem = pause
    quitItem = quit
  }

  private func applyBackground(_ status: [String: Any]) {
    let active = status["active"] as? Bool ?? false
    if let label = status["openLabel"] as? String, !label.isEmpty { openItem?.title = label }
    if let label = status["pauseAllLabel"] as? String, !label.isEmpty { pauseItem?.title = label }
    if let label = status["quitLabel"] as? String, !label.isEmpty { quitItem?.title = label }
    pauseItem?.isEnabled = active
    let title = active ? (status["menuTitle"] as? String ?? "") : ""
    statusItem?.button?.title = title.isEmpty ? "" : " \(title)"

    if active, activity == nil {
      // userInitiated includes idleSystemSleepDisabled and keeps App Nap away.
      activity = ProcessInfo.processInfo.beginActivity(
        options: .userInitiated, reason: "Synk is sending or receiving files")
    } else if !active, let token = activity {
      ProcessInfo.processInfo.endActivity(token)
      activity = nil
    }
  }

  @objc private func openApp() { showWindow() }

  @objc private func pauseAll() { command("pauseAll") }

  @objc private func quitApp() { NSApp.terminate(nil) }

  // MARK: files

  /// The user's real home directory (`NSHomeDirectory()` is the container in the sandbox).
  private func realHome() -> String? {
    guard let pw = getpwuid(getuid()), let dir = pw.pointee.pw_dir else { return nil }
    return String(cString: dir)
  }

  private func bookmark(path: String, readOnly: Bool) -> String? {
    var options: URL.BookmarkCreationOptions = [.withSecurityScope]
    if readOnly { options.insert(.securityScopeAllowOnlyReadAccess) }
    do {
      let data = try URL(fileURLWithPath: path).bookmarkData(
        options: options, includingResourceValuesForKeys: nil, relativeTo: nil)
      return data.base64EncodedString()
    } catch {
      // Not reachable through a user grant (e.g. inside the container): nothing to keep.
      return nil
    }
  }

  private func resolve(bookmark b64: String) -> String? {
    guard let data = Data(base64Encoded: b64) else { return nil }
    var stale = false
    guard
      let url = try? URL(
        resolvingBookmarkData: data, options: [.withSecurityScope], relativeTo: nil,
        bookmarkDataIsStale: &stale)
    else { return nil }
    if accessed[url.path] == nil {
      guard url.startAccessingSecurityScopedResource() else { return nil }
      accessed[url.path] = url
    }
    return url.path
  }

  private func chooseFolder(result: @escaping FlutterResult) {
    let panel = NSOpenPanel()
    panel.canChooseDirectories = true
    panel.canChooseFiles = false
    panel.canCreateDirectories = true
    panel.allowsMultipleSelection = false
    let finish: (NSApplication.ModalResponse) -> Void = { [weak self] response in
      guard response == .OK, let url = panel.url, let self = self,
        let b64 = self.bookmark(path: url.path, readOnly: false)
      else {
        result(nil)
        return
      }
      result(["path": url.path, "bookmark": b64])
    }
    if let window = window, window.isVisible {
      panel.beginSheetModal(for: window, completionHandler: finish)
    } else {
      finish(panel.runModal())
    }
  }
}
