import Flutter
import UIKit
import UniformTypeIdentifiers

/// `synk/platform` on iOS (`lib/platform/synk_platform.dart`): files to send, received
/// files, and free space. The rest of that channel (links, background status, push) has
/// no iOS side here and answers "not implemented", which Dart reads as a neutral value.
///
/// - Files to send (`pickFiles`): the system document picker in open mode
///   (`asCopy: false`), so a picked 1.5 GB video is read where it is, never copied into
///   the app. Each picked URL is security-scoped: access starts at once and stays open
///   while a send may read the file. `bookmark` makes a bookmark of the picked URL (iOS
///   bookmarks carry the security scope implicitly); Dart keeps it per send
///   (`SendSources`) and, at the next start, `resolveBookmark` resolves it and starts
///   access again before the engine re-opens its sources (PROTOCOL §11 R4, as on macOS).
///   `pruneCopies` (Android's name; on iOS no copy exists) stops access for files of sends
///   that ended. No Photos picker: Photos would hand over a re-encoded or copied file.
/// - Received files (`publishDownload`): the engine saves into the hidden
///   `Library/Application Support/incoming` (its `.synkpart` files never show in the
///   Files app; resume works there as everywhere, PROTOCOL §6). Once a file is Saved it
///   is moved into Documents (Files → On My iPhone → Synk) with a hard link and an
///   unlink: same volume, no copy, the bytes never change. A kill at any point leaves the
///   file under one of its two names and the call repeats safely (see `moveToDocuments`).
/// - `openFile` (Quick Look preview, else the "Open in" menu) and `shareFile` (the share
///   sheet) for a received file.
/// - `freeSpace`: `volumeAvailableCapacityForImportantUsage`, which counts space iOS can
///   purge for the app (the engine's own statvfs check does not).
final class SynkFiles: NSObject, FlutterPlugin, UIDocumentPickerDelegate,
  UIAdaptivePresentationControllerDelegate, UIDocumentInteractionControllerDelegate
{
  static let shared = SynkFiles()

  /// The engine's save folder under Application Support; `engine_start.dart` uses the
  /// same name.
  static let incomingFolder = "incoming"

  private var registrar: FlutterPluginRegistrar?
  private let work = DispatchQueue(label: "dev.synk.files", qos: .userInitiated)

  /// Security-scoped URLs being accessed, by normalised path (main thread only).
  private var accessed: [String: URL] = [:]
  /// When each path was last picked in this run (main thread only).
  private var picked: [String: Date] = [:]

  private var pickResult: FlutterResult?
  private var interaction: UIDocumentInteractionController?

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(
      name: "synk/platform", binaryMessenger: registrar.messenger())
    shared.registrar = registrar
    registrar.addMethodCallDelegate(shared, channel: channel)
    shared.prepareIncomingFolder()
  }

  func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let args = call.arguments as? [String: Any] ?? [:]
    switch call.method {
    case "pickFiles":
      pickFiles(result: result)
    case "bookmark":
      guard let path = args["path"] as? String, !path.isEmpty else {
        result(nil)
        return
      }
      result(bookmark(path: path))
    case "resolveBookmark":
      guard let b64 = args["bookmark"] as? String else {
        result(nil)
        return
      }
      result(resolve(bookmark: b64))
    case "pruneCopies":
      let keep = args["keep"] as? [String] ?? []
      let release = args["release"] as? [String] ?? []
      stopAccess(release: release, keep: Set(keep))
      result(nil)
    case "publishDownload":
      publish(args, result: result)
    case "openFile":
      result(open(args))
    case "shareFile":
      if share(args) {
        result(nil)
      } else {
        result(FlutterError(code: "failed", message: "nothing to share", details: nil))
      }
    case "freeSpace":
      result(Self.freeSpace(args["path"] as? String))
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: presenting

  /// The view controller on top of the app's window.
  private func presenter() -> UIViewController? {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    let active = scenes.filter { $0.activationState == .foregroundActive }
    let windows = (active.isEmpty ? scenes : active).flatMap { $0.windows }
    var top = (windows.first { $0.isKeyWindow } ?? windows.first)?.rootViewController
    if top == nil { top = registrar?.viewController }
    while let next = top?.presentedViewController, !next.isBeingDismissed {
      top = next
    }
    return top
  }

  private static func center(of view: UIView) -> CGRect {
    CGRect(x: view.bounds.midX, y: view.bounds.midY, width: 1, height: 1)
  }

  // MARK: files to send

  private func pickFiles(result: @escaping FlutterResult) {
    guard pickResult == nil, let presenter = presenter() else {
      result([])
      return
    }
    // Open mode: the file stays where it is (no copy into the app's tmp folder).
    let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.data], asCopy: false)
    picker.allowsMultipleSelection = true
    picker.delegate = self
    pickResult = result
    picker.presentationController?.delegate = self
    presenter.present(picker, animated: true)
  }

  func documentPicker(
    _ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]
  ) {
    guard let result = pickResult else { return }
    pickResult = nil
    let now = Date()
    for url in urls {
      startAccess(url)
      picked[Self.key(url.path)] = now
    }
    // Reading the size may wait for iCloud to download the file: off the main thread.
    work.async {
      let files = urls.compactMap { Self.describe($0) }
      DispatchQueue.main.async { result(files) }
    }
  }

  func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
    finishPickCancelled()
  }

  func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
    // Swiped down: same as Cancel.
    finishPickCancelled()
  }

  private func finishPickCancelled() {
    guard let result = pickResult else { return }
    pickResult = nil
    result([])
  }

  /// `{path, name, size}` of a picked regular file; nil for anything else. A coordinated
  /// read makes iCloud download an evicted file first.
  private static func describe(_ url: URL) -> [String: Any]? {
    var out: [String: Any]?
    var error: NSError?
    NSFileCoordinator(filePresenter: nil).coordinate(
      readingItemAt: url, options: [], error: &error
    ) { readable in
      guard
        let values = try? readable.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
        values.isRegularFile == true
      else { return }
      out = ["path": url.path, "name": url.lastPathComponent, "size": values.fileSize ?? 0]
    }
    return out
  }

  /// Starts access to a security-scoped URL once per path and keeps it until the sends
  /// that read the file have ended (`stopAccess`) or the app quits.
  @discardableResult
  private func startAccess(_ url: URL) -> Bool {
    let key = Self.key(url.path)
    if accessed[key] != nil { return true }
    guard url.startAccessingSecurityScopedResource() else { return false }
    accessed[key] = url
    return true
  }

  private func bookmark(path: String) -> String? {
    // The picked URL carries the security scope; a URL made from the path alone may not.
    let url = accessed[Self.key(path)] ?? URL(fileURLWithPath: path)
    do {
      return try url.bookmarkData(
        options: [], includingResourceValuesForKeys: nil, relativeTo: nil
      ).base64EncodedString()
    } catch {
      return nil
    }
  }

  private func resolve(bookmark b64: String) -> String? {
    guard let data = Data(base64Encoded: b64) else { return nil }
    var stale = false
    guard
      let url = try? URL(
        resolvingBookmarkData: data, options: [.withoutUI], relativeTo: nil,
        bookmarkDataIsStale: &stale)
    else { return nil }
    // A file inside the app's own container needs no scope (start answers false).
    if !startAccess(url), !FileManager.default.isReadableFile(atPath: url.path) {
      return nil
    }
    return url.path
  }

  /// Stops access to the files of sends that ended ([release]), except those still kept
  /// by another send and those picked again in the last hour (they may sit in the
  /// composer for a new send).
  private func stopAccess(release: [String], keep: Set<String>) {
    let kept = Set(keep.map(Self.key))
    let recent = Date().addingTimeInterval(-3600)
    for path in release {
      let key = Self.key(path)
      if kept.contains(key) { continue }
      if let at = picked[key], at > recent { continue }
      picked[key] = nil
      accessed.removeValue(forKey: key)?.stopAccessingSecurityScopedResource()
    }
  }

  /// One spelling per file (`/private/var/…` and `/var/…` name the same place).
  private static func key(_ path: String) -> String {
    URL(fileURLWithPath: path).standardizedFileURL.resolvingSymlinksInPath().path
  }

  // MARK: received files

  /// The engine's save folder: created here too, and left out of device backups (it
  /// holds only partial files and files about to move into Documents).
  private func prepareIncomingFolder() {
    work.async {
      guard
        let support = try? FileManager.default.url(
          for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
          create: true)
      else { return }
      var dir = support.appendingPathComponent(Self.incomingFolder, isDirectory: true)
      try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
      var values = URLResourceValues()
      values.isExcludedFromBackup = true
      try? dir.setResourceValues(values)
    }
  }

  private func publish(_ args: [String: Any], result: @escaping FlutterResult) {
    guard let path = args["path"] as? String, !path.isEmpty else {
      result(FlutterError(code: "failed", message: "path missing", details: nil))
      return
    }
    let name = args["name"] as? String ?? ""
    work.async {
      let answer: Any
      do {
        answer = try Self.moveToDocuments(path: path, name: name)
      } catch {
        answer = FlutterError(code: "failed", message: "\(error)", details: nil)
      }
      DispatchQueue.main.async { result(answer) }
    }
  }

  private enum FilesError: Error {
    case missing
    case notAFile
    case posix(Int32)
  }

  /// Moves a Saved file into Documents under a free name (`name`, `name (1)`, … as the
  /// engine numbers names) and answers `{uri, displayPath}`. Runs on `work`, one at a
  /// time.
  ///
  /// Order: hard-link into Documents → fsync Documents → record `path → new path` in a
  /// small journal (fsynced) → unlink the original → fsync its folder. A kill before the
  /// unlink leaves both names on one inode; the repeat finds the link by inode and
  /// reuses it. A kill after it leaves the original gone; the repeat finds the new path
  /// in the journal. The bytes are never copied or rewritten.
  private static func moveToDocuments(path: String, name: String) throws -> [String: Any] {
    let fm = FileManager.default
    let docs = try fm.url(
      for: .documentDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
    let src = URL(fileURLWithPath: rebased(path))
    if fm.fileExists(atPath: src.path), isInside(src, docs) {
      // Saved into Documents by an earlier build: already visible.
      return answer(src, docs: docs)
    }
    var journal = loadJournal()
    var srcStat = stat()
    guard lstat(src.path, &srcStat) == 0 else {
      if let done = journal.last(where: { $0.count == 2 && $0[0] == path })?[1] {
        let moved = URL(fileURLWithPath: rebased(done))
        if fm.fileExists(atPath: moved.path) { return answer(moved, docs: docs) }
      }
      throw FilesError.missing
    }
    guard (srcStat.st_mode & S_IFMT) == S_IFREG, !src.lastPathComponent.hasSuffix(".synkpart")
    else { throw FilesError.notAFile }

    let base = cleanName(name, fallback: src.lastPathComponent)
    var target: URL?
    var n = 0
    while target == nil {
      let candidate = docs.appendingPathComponent(n == 0 ? base : numbered(base, n))
      var st = stat()
      if lstat(candidate.path, &st) == 0 {
        if st.st_ino == srcStat.st_ino && st.st_dev == srcStat.st_dev {
          target = candidate  // linked before a kill
        }
      } else if link(src.path, candidate.path) == 0 {
        target = candidate
      } else if errno != EEXIST {
        throw FilesError.posix(errno)
      }
      n += 1
      if n > 100_000 { throw FilesError.posix(EEXIST) }
    }
    guard let dst = target else { throw FilesError.missing }
    syncDirectory(docs)

    journal.removeAll { $0.first == path }
    journal.append([path, dst.path])
    if journal.count > 256 { journal.removeFirst(journal.count - 256) }
    try saveJournal(journal)

    // Best effort: if the unlink fails, the file is still in Documents and the extra name
    // costs no space.
    _ = unlink(src.path)
    syncDirectory(src.deletingLastPathComponent())
    return answer(dst, docs: docs)
  }

  private static func answer(_ file: URL, docs: URL) -> [String: Any] {
    let display =
      (Bundle.main.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
      ?? "Synk"
    let docsPath = key(docs.path)
    let filePath = key(file.path)
    let relative =
      filePath.hasPrefix(docsPath + "/")
      ? String(filePath.dropFirst(docsPath.count + 1)) : file.lastPathComponent
    return ["uri": file.absoluteString, "displayPath": "\(display)/\(relative)"]
  }

  private static func isInside(_ file: URL, _ dir: URL) -> Bool {
    key(file.path).hasPrefix(key(dir.path) + "/")
  }

  private static func cleanName(_ name: String, fallback: String) -> String {
    let base = (name as NSString).lastPathComponent
    return base.isEmpty || base == "." || base == ".." || base == "/" ? fallback : base
  }

  /// `photo (2).jpg`, as `synk_core::names::numbered`.
  private static func numbered(_ name: String, _ n: Int) -> String {
    if let dot = name.lastIndex(of: "."), dot > name.startIndex {
      return "\(name[..<dot]) (\(n))\(name[dot...])"
    }
    return "\(name) (\(n))"
  }

  /// The same file in this install's data container when [path] names an earlier one
  /// (iOS moves the container when the app is updated or reinstalled).
  private static func rebased(_ path: String) -> String {
    let fm = FileManager.default
    if fm.fileExists(atPath: path) { return path }
    guard path.contains("/Containers/Data/Application/") else { return path }
    for marker in ["/Documents/", "/Library/"] {
      if let range = path.range(of: marker) {
        let candidate = NSHomeDirectory() + String(path[range.lowerBound...])
        if fm.fileExists(atPath: candidate) { return candidate }
      }
    }
    return path
  }

  private static func journalURL() throws -> URL {
    try FileManager.default.url(
      for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
      create: true
    ).appendingPathComponent("published-files.json")
  }

  /// `[[original path, path in Documents]]`, newest last.
  private static func loadJournal() -> [[String]] {
    guard let url = try? journalURL(), let data = try? Data(contentsOf: url),
      let pairs = try? JSONSerialization.jsonObject(with: data) as? [[String]]
    else { return [] }
    return pairs
  }

  /// Written to a temporary file, fsynced, renamed over the journal, folder fsynced.
  private static func saveJournal(_ pairs: [[String]]) throws {
    let url = try journalURL()
    let data = try JSONSerialization.data(withJSONObject: pairs)
    let tmp = url.appendingPathExtension("tmp")
    guard FileManager.default.createFile(atPath: tmp.path, contents: nil) else {
      throw FilesError.posix(errno)
    }
    let handle = try FileHandle(forWritingTo: tmp)
    do {
      try handle.write(contentsOf: data)
      try handle.synchronize()
      try handle.close()
    } catch {
      try? handle.close()
      throw error
    }
    guard rename(tmp.path, url.path) == 0 else { throw FilesError.posix(errno) }
    syncDirectory(url.deletingLastPathComponent())
  }

  private static func syncDirectory(_ dir: URL) {
    let fd = Darwin.open(dir.path, O_RDONLY)
    guard fd >= 0 else { return }
    _ = fsync(fd)
    _ = close(fd)
  }

  // MARK: open and share

  /// The received file: the published URI (a `file://` URL in Documents) when given,
  /// else the engine's path.
  private func target(_ args: [String: Any]) -> URL? {
    var candidates: [String] = []
    if let uri = args["uri"] as? String, let url = URL(string: uri), url.isFileURL {
      candidates.append(url.path)
    }
    if let path = args["path"] as? String, !path.isEmpty {
      candidates.append(path)
    }
    for candidate in candidates {
      let path = Self.rebased(candidate)
      if FileManager.default.fileExists(atPath: path) { return URL(fileURLWithPath: path) }
    }
    return nil
  }

  /// Quick Look, or the "Open in" menu for a type Quick Look cannot show. False when
  /// neither appeared.
  private func open(_ args: [String: Any]) -> Bool {
    guard let url = target(args), let presenter = presenter() else { return false }
    let controller = UIDocumentInteractionController(url: url)
    controller.delegate = self
    interaction = controller
    if controller.presentPreview(animated: true) { return true }
    if controller.presentOptionsMenu(
      from: Self.center(of: presenter.view), in: presenter.view, animated: true)
    {
      return true
    }
    interaction = nil
    return false
  }

  private func share(_ args: [String: Any]) -> Bool {
    guard let url = target(args), let presenter = presenter() else { return false }
    let sheet = UIActivityViewController(activityItems: [url], applicationActivities: nil)
    if let popover = sheet.popoverPresentationController {
      // iPad needs an anchor or it throws.
      popover.sourceView = presenter.view
      popover.sourceRect = Self.center(of: presenter.view)
      popover.permittedArrowDirections = []
    }
    presenter.present(sheet, animated: true)
    return true
  }

  func documentInteractionControllerViewControllerForPreview(
    _ controller: UIDocumentInteractionController
  ) -> UIViewController {
    presenter() ?? UIViewController()
  }

  func documentInteractionControllerDidEndPreview(_ controller: UIDocumentInteractionController)
  {
    interaction = nil
  }

  func documentInteractionControllerDidDismissOptionsMenu(
    _ controller: UIDocumentInteractionController
  ) {
    interaction = nil
  }

  // MARK: free space

  /// Bytes iOS can make available for important data on the volume of [path] (including
  /// purgeable space); nil when unknown.
  private static func freeSpace(_ path: String?) -> NSNumber? {
    var url = URL(fileURLWithPath: path ?? NSHomeDirectory())
    if !FileManager.default.fileExists(atPath: url.path) {
      url = URL(fileURLWithPath: NSHomeDirectory())
    }
    guard
      let values = try? url.resourceValues(forKeys: [
        .volumeAvailableCapacityForImportantUsageKey
      ]),
      let bytes = values.volumeAvailableCapacityForImportantUsage
    else { return nil }
    return NSNumber(value: bytes)
  }
}
