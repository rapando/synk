import Cocoa
import FlutterMacOS

@main
class AppDelegate: FlutterAppDelegate {
  /// Closing the window keeps Synk (and the engine) running in the menu bar (SPEC §7);
  /// Quit is in the menu-bar item and the app menu.
  override func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    return false
  }

  override func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool {
    return true
  }

  override func applicationDidFinishLaunching(_ notification: Notification) {
    super.applicationDidFinishLaunching(notification)
    SynkPlatformChannel.shared.installStatusItem()
  }

  /// Clicking the Dock icon with the window closed shows it again.
  override func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool)
    -> Bool
  {
    if !flag { SynkPlatformChannel.shared.showWindow() }
    return true
  }

  /// `synk://i/<token>` (CFBundleURLTypes in Info.plist) → Dart's `openInvite`.
  override func application(_ application: NSApplication, open urls: [URL]) {
    for url in urls where url.scheme == "synk" || url.scheme == "https" {
      SynkPlatformChannel.shared.deliver(["type": "invite", "link": url.absoluteString])
    }
    SynkPlatformChannel.shared.showWindow()
  }
}
