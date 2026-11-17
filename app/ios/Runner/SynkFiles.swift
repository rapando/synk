import Flutter
import PhotosUI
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
///   that ended, and deletes staged gallery files (below) the same way.
/// - Photos and videos (`pickMedia`): `PHPickerViewController` (no photo-library permission),
///   images and videos, any number, `preferredAssetRepresentationMode = .current` so the
///   original is handed over untouched (HEIC stays HEIC, MOV stays MOV). The picker's
///   `loadFileRepresentation` file lives in the app's tmp folder only for the duration of
///   its completion handler; it is renamed (not copied) into
///   `Library/Application Support/outgoing/<uuid>/<original name>` on the same volume, so
///   the engine reads a plain path that survives a restart. `preparing` (true/false) goes to
///   Dart while the picker's own copy runs; `cancelPick` cancels it. Staged files are
///   removed by `pruneCopies` once their send ended (or after a day when nothing records
///   them, which is the clean-up of stale staging at launch).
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
  UIAdaptivePresentationControllerDelegate, UIDocumentInteractionControllerDelegate,
  PHPickerViewControllerDelegate
{
  static let shared = SynkFiles()

  /// The engine's save folder under Application Support; `engine_start.dart` uses the
  /// same name.
  static let incomingFolder = "incoming"

  /// Staged photos and videos to send, under Application Support (not tmp, which iOS clears).
  static let outgoingFolder = "outgoing"
  private static let staleStagingAge: TimeInterval = 24 * 3600

  private var registrar: FlutterPluginRegistrar?
  private let work = DispatchQueue(label: "dev.synk.files", qos: .userInitiated)

  /// Security-scoped URLs being accessed, by normalised path (main thread only).
  private var accessed: [String: URL] = [:]
  /// When each path was last picked in this run (main thread only).
  private var picked: [String: Date] = [:]

  private var channel: FlutterMethodChannel?
  private var pickResult: FlutterResult?

  /// Gallery pick in progress (main thread only).
  private var mediaResult: FlutterResult?
  private var mediaProgress: Progress?
  private var mediaCancelled = false
  private var interaction: UIDocumentInteractionController?

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(
      name: "synk/platform", binaryMessenger: registrar.messenger())
    shared.registrar = registrar
    shared.channel = channel
    registrar.addMethodCallDelegate(shared, channel: channel)
    shared.prepareIncomingFolder()
  }

  func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let args = call.arguments as? [String: Any] ?? [:]
    switch call.method {
    case "pickFiles":
      pickFiles(result: result)
    case "pickMedia":
      pickMedia(result: result)
    case "cancelPick":
      cancelMedia()
      result(nil)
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
      work.async { Self.pruneStaged(keep: Set(keep), release: release) }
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

  // MARK: photos and videos to send

  private func pickMedia(result: @escaping FlutterResult) {
    guard mediaResult == nil, pickResult == nil, let presenter = presenter() else {
      result(["files": []])
      return
    }
    // No photo library argument: the out-of-process picker needs no permission.
    var config = PHPickerConfiguration()
    config.filter = .any(of: [.images, .videos])
    config.selectionLimit = 0
    // The original, not a transcoded copy (HEIC stays HEIC, MOV stays MOV).
    config.preferredAssetRepresentationMode = .current
    let picker = PHPickerViewController(configuration: config)
    picker.delegate = self
    mediaResult = result
    presenter.present(picker, animated: true)
  }

  func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
    picker.dismiss(animated: true)
    guard mediaResult != nil else { return }
    if results.isEmpty {
      finishMedia(files: [], lowSpace: false)
      return
    }
    mediaCancelled = false
    channel?.invokeMethod("preparing", arguments: true)
    stage(results.map { $0.itemProvider }, index: 0, staged: [], lowSpace: false)
  }

  /// Stages the picked items one after another (one temporary file at a time).
  private func stage(
    _ items: [NSItemProvider], index: Int, staged: [[String: Any]], lowSpace: Bool
  ) {
    if mediaCancelled || index >= items.count {
      finishMedia(files: staged, lowSpace: lowSpace)
      return
    }
    let provider = items[index]
    let type = provider.registeredTypeIdentifiers.first {
      guard let t = UTType($0) else { return false }
      return t.conforms(to: .image) || t.conforms(to: .movie)
    }
    guard let type else {
      stage(items, index: index + 1, staged: staged, lowSpace: lowSpace)
      return
    }
    // The file at `url` exists only until this handler returns: adopt it here.
    mediaProgress = provider.loadFileRepresentation(forTypeIdentifier: type) {
      [weak self] url, error in
      var entry: [String: Any]?
      if let url { entry = Self.adopt(url, type: type) }
      let full = (error as NSError?)?.code == NSFileWriteOutOfSpaceError
      DispatchQueue.main.async {
        guard let self else { return }
        var next = staged
        if let entry { next.append(entry) }
        self.stage(items, index: index + 1, staged: next, lowSpace: lowSpace || full)
      }
    }
  }

  private func finishMedia(files: [[String: Any]], lowSpace: Bool) {
    guard let result = mediaResult else { return }
    mediaResult = nil
    mediaProgress = nil
    var out = files
    if mediaCancelled {
      for f in files { Self.removeStaged(path: f["path"] as? String) }
      out = []
    }
    mediaCancelled = false
    channel?.invokeMethod("preparing", arguments: false)
    var answer: [String: Any] = ["files": out]
    if lowSpace && out.isEmpty { answer["problem"] = "lowSpace" }
    result(answer)
  }

  private func cancelMedia() {
    guard mediaResult != nil else { return }
    mediaCancelled = true
    mediaProgress?.cancel()
  }

  /// Renames the picker's temporary file into its own folder under `outgoing` (same
  /// volume: no copy) and answers `{path, name, size}`; nil when it cannot.
  private static func adopt(_ temp: URL, type: String) -> [String: Any]? {
    let fm = FileManager.default
    guard
      let support = try? fm.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
        create: true)
    else { return nil }
    let dir = support.appendingPathComponent(outgoingFolder, isDirectory: true)
      .appendingPathComponent(UUID().uuidString, isDirectory: true)
    var name = cleanName(temp.lastPathComponent, fallback: "file")
    if (name as NSString).pathExtension.isEmpty,
      let ext = UTType(type)?.preferredFilenameExtension
    {
      name += "." + ext
    }
    let dest = dir.appendingPathComponent(name)
    do {
      try fm.createDirectory(at: dir, withIntermediateDirectories: true)
      try fm.moveItem(at: temp, to: dest)
      let size = (try? dest.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
      return ["path": dest.path, "name": name, "size": size]
    } catch {
      try? fm.removeItem(at: dir)
      return nil
    }
  }

  /// Removes a staged file and its folder (only inside `outgoing`).
  private static func removeStaged(path: String?) {
    guard let path, let dir = stagingDir(of: path) else { return }
    try? FileManager.default.removeItem(at: dir)
  }

  /// `outgoing/<uuid>` when [path] is a file directly inside one; nil otherwise.
  private static func stagingDir(of path: String) -> URL? {
    guard
      let support = try? FileManager.default.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
        create: false)
    else { return nil }
    let root = key(support.appendingPathComponent(outgoingFolder).path)
    let dir = URL(fileURLWithPath: path).deletingLastPathComponent()
    guard key(dir.deletingLastPathComponent().path) == root else { return nil }
    return dir
  }

  /// Deletes the staged folders of [release]d files that nothing in [keep] uses, and any
  /// other folder older than a day that is not in [keep] (stale staging; runs at every
  /// launch through Dart's `pruneCopies`).
  private static func pruneStaged(keep: Set<String>, release: [String]) {
    let fm = FileManager.default
    guard
      let support = try? fm.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
        create: false)
    else { return }
    let root = support.appendingPathComponent(outgoingFolder, isDirectory: true)
    let keepDirs = Set(keep.compactMap { stagingDir(of: $0) }.map { key($0.path) })
    for path in release {
      if let dir = stagingDir(of: path), !keepDirs.contains(key(dir.path)) {
        try? fm.removeItem(at: dir)
      }
    }
    let cutoff = Date().addingTimeInterval(-staleStagingAge)
    let dirs =
      (try? fm.contentsOfDirectory(
        at: root, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
    for dir in dirs where !keepDirs.contains(key(dir.path)) {
      let modified = (try? dir.resourceValues(forKeys: [.contentModificationDateKey]))?
        .contentModificationDate
      if let modified, modified < cutoff { try? fm.removeItem(at: dir) }
    }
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

  // MARK: files opened from another app

  /// Files handed to the app through "Copy to Synk" / "Open in Synk" (document types in
  /// Info.plist; `SynkAppPlugin` forwards the URLs here). Calls [done] on the main thread
  /// with `{path, name, size}` per regular file; folders and unreadable URLs are skipped.
  ///
  /// - In place (Files, iCloud Drive, other providers): the URL is security-scoped. Access
  ///   starts and stays open like a picked file, so a big file is never copied, and `bookmark`
  ///   keeps it readable after a restart.
  /// - A copy iOS made inside the app's own container (`Documents/Inbox`, tmp): renamed (same
  ///   volume, no copy) into `Application Support/outgoing/<uuid>/<name>`, the staging the
  ///   gallery pick uses, so `pruneCopies` removes it when its send ended (or after a day when
  ///   nothing records it).
  func receiveOpened(_ urls: [URL], done: @escaping ([[String: Any]]) -> Void) {
    var scoped: [URL] = []
    var own: [URL] = []
    for url in urls where url.isFileURL {
      if Self.isInsideContainer(url) {
        own.append(url)
      } else if startAccess(url) {
        scoped.append(url)
        picked[Self.key(url.path)] = Date()
      }
    }
    work.async {
      var out: [[String: Any]] = []
      for url in scoped {
        if let entry = Self.describe(url) { out.append(entry) }
      }
      for url in own {
        if let entry = Self.adoptOwn(url) { out.append(entry) }
      }
      DispatchQueue.main.async { done(out) }
    }
  }

  /// True for a file inside this app's container (its Inbox copy), which needs no scope.
  private static func isInsideContainer(_ url: URL) -> Bool {
    isInside(url, URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true))
  }

  /// Renames an Inbox copy into its own `outgoing/<uuid>` folder; nil when it is not a regular
  /// file or cannot move.
  private static func adoptOwn(_ url: URL) -> [String: Any]? {
    let fm = FileManager.default
    guard
      let values = try? url.resourceValues(forKeys: [.isRegularFileKey]),
      values.isRegularFile == true,
      let support = try? fm.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
        create: true)
    else { return nil }
    let dir = support.appendingPathComponent(outgoingFolder, isDirectory: true)
      .appendingPathComponent(UUID().uuidString, isDirectory: true)
    let name = cleanName(url.lastPathComponent, fallback: "file")
    let dest = dir.appendingPathComponent(name)
    do {
      try fm.createDirectory(at: dir, withIntermediateDirectories: true)
      try fm.moveItem(at: url, to: dest)
      let size = (try? dest.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
      return ["path": dest.path, "name": name, "size": size]
    } catch {
      try? fm.removeItem(at: dir)
      return nil
    }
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
      for name in [Self.incomingFolder, Self.outgoingFolder] {
        var dir = support.appendingPathComponent(name, isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? dir.setResourceValues(values)
      }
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
