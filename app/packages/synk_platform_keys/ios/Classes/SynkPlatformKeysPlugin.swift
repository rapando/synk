import CryptoKit
import CryptoTokenKit
import Flutter
import Foundation
import LocalAuthentication
import Security
import UIKit
import os

/// Synk's hardware keys on iOS (phase 3; PROTOCOL §3, device-identity skill). Same
/// channel, methods, and answers as the macOS plugin; iOS differences are noted here.
///
/// - Device key: a Secure Enclave P-256 key (CryptoKit) with access control
///   `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `.privateKeyUsage + .userPresence`
///   (Face ID / Touch ID or the device passcode; not bound to the current biometry
///   set, so re-enrolling a face keeps the identity). The private key never leaves the
///   Secure Enclave: CryptoKit hands out only an SE-encrypted blob, which this plugin
///   stores as a Keychain item (`…WhenUnlockedThisDeviceOnly`, not synchronizable, so
///   it is never synced to iCloud or restored onto another device). There is no
///   non-Secure-Enclave fallback on iOS: without a Secure Enclave (the simulator) key
///   creation answers `failed`.
/// - Signing: ONE `LAContext` is evaluated once (`.deviceOwnerAuthentication`) and
///   reused for every signature of the call, so registration's two signatures take
///   one Face ID prompt.
/// - Wrapping key: a 256-bit AES-GCM key in the Keychain with no user presence
///   (`…WhenUnlockedThisDeviceOnly`, not synchronizable).
/// - Unlock: the same LocalAuthentication prompt for the app lock.
/// - Reinstall: iOS keeps Keychain items after the app is deleted, but not the app's
///   data. On the first key call of an install (no install marker in Application
///   Support) the plugin deletes the device key and wrapping key left by an earlier
///   install, so a reinstall starts as a new device, as on Android.
///
/// Every answer is a dictionary `{status, …, detail}`; nothing is thrown to Dart. Keys,
/// signatures, and wrapped bytes are never logged. `unavailable` means only that this
/// device has no passcode; every other problem (Secure Enclave, Keychain status codes)
/// is `failed` with its code in `detail`.
public class SynkPlatformKeysPlugin: NSObject, FlutterPlugin {
  private static let log = Logger(subsystem: "dev.synk.synk", category: "platform-keys")

  private let keychain = Keychain()
  /// Keychain and Secure Enclave work, one call at a time.
  private let worker = DispatchQueue(label: "dev.synk.platform-keys")
  /// Main thread only.
  private var promptOpen = false
  /// Worker queue only.
  private var installChecked = false

  public static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(
      name: "dev.synk/platform_keys", binaryMessenger: registrar.messenger())
    registrar.addMethodCallDelegate(SynkPlatformKeysPlugin(), channel: channel)
  }

  public func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let args = call.arguments as? [String: Any] ?? [:]
    let reply: ([String: Any]) -> Void = { answer in
      DispatchQueue.main.async { result(answer) }
    }
    switch call.method {
    case "deviceKey":
      let create = args["create"] as? Bool ?? false
      work(reply) { self.deviceKey(create: create) }
    case "deleteDeviceKey":
      work(reply) { self.deleteKeys() }
    case "sign":
      let messages = (args["messages"] as? [FlutterStandardTypedData] ?? []).map { $0.data }
      sign(messages, reason: Self.reason(args), reply: reply)
    case "wrap":
      guard let data = (args["data"] as? FlutterStandardTypedData)?.data else {
        return reply(Self.status("failed", "no data"))
      }
      work(reply) { self.wrap(data) }
    case "unwrap":
      guard let data = (args["data"] as? FlutterStandardTypedData)?.data else {
        return reply(Self.status("failed", "no data"))
      }
      work(reply) { self.unwrap(data) }
    case "unlock":
      authenticate(reason: Self.reason(args)) { outcome, _ in reply(outcome) }
    case "deviceInfo":
      reply(Self.deviceInfo())
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: - Device info

  /// The device name; whether Face ID / Touch ID is enrolled and usable now, and which
  /// one (`biometryType`: `faceID`, `touchID`, `opticID`, `none`). `unavailable` (with
  /// the same fields) when the device has no passcode. Main thread (UIDevice).
  private static func deviceInfo() -> [String: Any] {
    let bio = LAContext()
    let biometrics = bio.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil)
    // Set by canEvaluatePolicy whatever it answered.
    let type: String
    switch bio.biometryType {
    case .faceID: type = "faceID"
    case .touchID: type = "touchID"
    default:
      if #available(iOS 17.0, *), bio.biometryType == .opticID {
        type = "opticID"
      } else {
        type = "none"
      }
    }
    var answer: [String: Any] = [
      "status": "ok",
      "name": UIDevice.current.name,
      "biometrics": biometrics,
      "biometryType": type,
      // What the Dart side reads (`DeviceInfo.biometricKind`): face, touch or absent.
      "biometricKind": type == "faceID" ? "face" : (type == "touchID" ? "touch" : "unknown"),
      "platform": "ios",
      "stableId": stableId(),
      "model": machineIdentifier(),
      "osVersion": "iOS \(UIDevice.current.systemVersion)",
    ]
    if let none = noPasscode() {
      answer.merge(none) { _, new in new }
    }
    return answer
  }

  /// The `utsname` machine identifier, e.g. "iPhone15,2".
  private static func machineIdentifier() -> String {
    var info = utsname()
    uname(&info)
    return withUnsafePointer(to: &info.machine) {
      $0.withMemoryRebound(to: CChar.self, capacity: Int(_SYS_NAMELEN)) { String(cString: $0) }
    }
  }

  /// Service of the stable-id Keychain item. A SEPARATE item from the key material
  /// (`Keychain.service`): `checkInstall` only deletes `deviceAccount` and `wrapAccount`
  /// under that service, so this id survives app deletion and reinstall by design.
  private static let stableIdService = "dev.synk.platform-keys.stable-id"
  private static let stableIdAccount = "stable-id"

  /// A random 32-byte id (hex) made once and kept in the Keychain
  /// (`AfterFirstUnlockThisDeviceOnly`, not synchronizable), so it survives reinstalling.
  /// Falls back to `identifierForVendor`, then "" (unknown). Never logged.
  private static func stableId() -> String {
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: stableIdService,
      kSecAttrAccount as String: stableIdAccount,
    ]
    var read = query
    read[kSecReturnData as String] = true
    read[kSecMatchLimit as String] = kSecMatchLimitOne
    var out: CFTypeRef?
    if SecItemCopyMatching(read as CFDictionary, &out) == errSecSuccess,
      let data = out as? Data, data.count == 32
    {
      return data.map { String(format: "%02x", $0) }.joined()
    }
    var bytes = [UInt8](repeating: 0, count: 32)
    if SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess {
      var add = query
      add[kSecValueData as String] = Data(bytes)
      add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
      add[kSecAttrSynchronizable as String] = false
      let status = SecItemAdd(add as CFDictionary, nil)
      if status == errSecSuccess {
        return bytes.map { String(format: "%02x", $0) }.joined()
      }
      if status == errSecDuplicateItem {
        // Raced with another reader, or an unreadable (locked) item: read once more.
        if SecItemCopyMatching(read as CFDictionary, &out) == errSecSuccess,
          let data = out as? Data, data.count == 32
        {
          return data.map { String(format: "%02x", $0) }.joined()
        }
      }
    }
    return UIDevice.current.identifierForVendor?.uuidString ?? ""
  }

  /// `unavailable` when the device has no passcode (so nothing can authenticate the
  /// user); nil otherwise.
  private static func noPasscode() -> [String: Any]? {
    var error: NSError?
    if LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) { return nil }
    guard let error, error.domain == LAError.errorDomain,
      error.code == LAError.Code.passcodeNotSet.rawValue
    else { return nil }
    return status("unavailable", "no device passcode")
  }

  // MARK: - Install marker

  /// Keychain items outlive an uninstall on iOS; the app's data does not. On the first
  /// key call of this install, delete what an earlier install left, then record the
  /// install in a marker file (no file protection, so it reads before first unlock and
  /// a locked launch never mistakes itself for a new install). The marker and its
  /// folder are excluded from backup: a restored backup has no marker, so keys that a
  /// same-device restore brings back are cleared instead of resurrected. nil when done;
  /// else the `failed` answer, and no key is touched or created.
  private func checkInstall() -> [String: Any]? {
    if installChecked { return nil }
    let files = FileManager.default
    let dir: URL
    do {
      dir = try files.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil,
        create: true
      ).appendingPathComponent("dev.synk.platform-keys", isDirectory: true)
    } catch {
      return Self.status("failed", "no app data folder: \(Self.describe(error))")
    }
    let marker = dir.appendingPathComponent("installed")
    if files.fileExists(atPath: marker.path) {
      // Markers written before backup exclusion: exclude them now (best effort).
      try? Self.excludeFromBackup(marker)
      try? Self.excludeFromBackup(dir)
      installChecked = true
      return nil
    }
    let deviceStatus = keychain.delete(Self.deviceAccount)
    let wrapStatus = keychain.delete(Self.wrapAccount)
    for code in [deviceStatus, wrapStatus] where !Self.deleted(code) {
      return Self.status(
        "failed", "could not clear an earlier install's keys: \(KeychainError(status: code))")
    }
    if deviceStatus == errSecSuccess || wrapStatus == errSecSuccess {
      Self.log.info("new install: removed the keys an earlier install left in the Keychain")
    }
    do {
      try files.createDirectory(
        at: dir, withIntermediateDirectories: true,
        attributes: [.protectionKey: FileProtectionType.none])
      try Data().write(to: marker, options: [.atomic, .noFileProtection])
      try Self.excludeFromBackup(dir)
      try Self.excludeFromBackup(marker)
    } catch {
      return Self.status("failed", "could not record this install: \(Self.describe(error))")
    }
    installChecked = true
    return nil
  }

  private static func excludeFromBackup(_ url: URL) throws {
    var url = url
    var values = URLResourceValues()
    values.isExcludedFromBackup = true
    try url.setResourceValues(values)
  }

  // MARK: - Device key

  private static let deviceAccount = "device-key"
  private static let wrapAccount = "wrap-key"

  /// Stored device-key record: one kind byte, then the key. Same kinds as macOS; iOS
  /// only ever writes `secureEnclave`.
  private static let secureEnclaveKind: UInt8 = 1

  private enum LoadResult {
    /// The CryptoKit Secure Enclave `dataRepresentation` (SE-encrypted; useless elsewhere).
    case loaded(Data)
    case missing
    case invalidated(String)
    /// The Keychain answered with an error (detail: its status code).
    case failed(String)
  }

  /// Looks the key up without any user interaction.
  private func loadDeviceKey() -> LoadResult {
    let record: Data?
    do {
      record = try keychain.read(Self.deviceAccount)
    } catch {
      return .failed("could not read the device key: \(Self.describe(error))")
    }
    guard let record, let first = record.first else { return .missing }
    guard first == Self.secureEnclaveKind else {
      return .invalidated("unknown device key record")
    }
    let body = Data(record.dropFirst())
    // Fails when the Secure Enclave cannot open the blob (another device, SE reset, or
    // no Secure Enclave at all).
    guard (try? SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: body)) != nil else {
      return .invalidated("the Secure Enclave no longer opens the device key")
    }
    return .loaded(body)
  }

  private func deviceKey(create: Bool) -> [String: Any] {
    if let failed = checkInstall() { return failed }
    switch loadDeviceKey() {
    case .loaded(let blob):
      guard let key = try? SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: blob) else {
        return Self.status("failed", "the device key has no public key")
      }
      return ["status": "ready", "publicKey": FlutterStandardTypedData(bytes: key.publicKey.x963Representation)]
    case .failed(let why):
      return Self.status("failed", why)
    case .invalidated(let why):
      if !create { return Self.status("invalidated", why) }
      keychain.delete(Self.deviceAccount)
    case .missing:
      if !create { return ["status": "missing"] }
    }
    // The simulator and very old devices: no Secure Enclave, and no fallback on iOS.
    guard SecureEnclave.isAvailable else {
      return Self.status("failed", "this device has no Secure Enclave")
    }
    // A key that needs user presence is of no use on a device without a passcode.
    if let none = Self.noPasscode() { return none }
    var cfError: Unmanaged<CFError>?
    guard
      let access = SecAccessControlCreateWithFlags(
        nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        [.privateKeyUsage, .userPresence], &cfError)
    else {
      let code = cfError.map { CFErrorGetCode($0.takeRetainedValue()) } ?? -1
      return Self.status("failed", "could not create the device key: access control \(code)")
    }
    let key: SecureEnclave.P256.Signing.PrivateKey
    do {
      key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
    } catch {
      return Self.status("failed", "could not create the device key: \(Self.describe(error))")
    }
    do {
      try keychain.write(
        Self.deviceAccount, Data([Self.secureEnclaveKind]) + key.dataRepresentation)
    } catch {
      return Self.status("failed", "could not store the device key: \(Self.describe(error))")
    }
    Self.log.info("device key created in the Secure Enclave")
    return ["status": "ready", "publicKey": FlutterStandardTypedData(bytes: key.publicKey.x963Representation)]
  }

  /// Deletes the device key (its SE blob: without it the Secure Enclave key can never be
  /// used again) and the wrapping key. `ok` when both are gone (or were never there).
  private func deleteKeys() -> [String: Any] {
    let deviceStatus = keychain.delete(Self.deviceAccount)
    let wrapStatus = keychain.delete(Self.wrapAccount)
    guard Self.deleted(deviceStatus) else {
      return Self.status("failed", "could not delete the device key: \(KeychainError(status: deviceStatus).description)")
    }
    guard Self.deleted(wrapStatus) else {
      return Self.status("failed", "could not delete the wrapping key: \(KeychainError(status: wrapStatus).description)")
    }
    return ["status": "ok"]
  }

  private static func deleted(_ status: OSStatus) -> Bool {
    status == errSecSuccess || status == errSecItemNotFound
  }

  // MARK: - Signing

  private func sign(_ messages: [Data], reason: String, reply: @escaping ([String: Any]) -> Void) {
    if messages.isEmpty {
      return reply(["status": "signed", "signatures": [FlutterStandardTypedData]()])
    }
    // Check the key before asking the user for anything.
    work({ pre in
      guard pre["status"] as? String == "ok" else { return reply(pre) }
      self.authenticate(reason: reason) { outcome, context in
        guard let context else { return reply(outcome) }
        self.work(reply) { self.signAll(messages, context: context) }
      }
    }) {
      if let failed = self.checkInstall() { return failed }
      switch self.loadDeviceKey() {
      case .loaded: return ["status": "ok"]
      // A key that is gone after registration can never sign again.
      case .missing: return Self.status("invalidated", "the device key is missing")
      case .invalidated(let why): return Self.status("invalidated", why)
      case .failed(let why): return Self.status("failed", why)
      }
    }
  }

  /// Signs every message with the already-evaluated `context`; all or nothing.
  private func signAll(_ messages: [Data], context: LAContext) -> [String: Any] {
    defer { context.invalidate() }
    let blob: Data
    switch loadDeviceKey() {
    case .loaded(let found): blob = found
    case .failed(let why): return Self.status("failed", why)
    case .missing: return Self.status("invalidated", "the device key is missing")
    case .invalidated(let why): return Self.status("invalidated", why)
    }
    let key: SecureEnclave.P256.Signing.PrivateKey
    do {
      key = try SecureEnclave.P256.Signing.PrivateKey(
        dataRepresentation: blob, authenticationContext: context)
    } catch {
      // The Secure Enclave no longer opens the key.
      return Self.status("invalidated", "the Secure Enclave no longer opens the device key")
    }
    do {
      let signatures = try messages.map { try key.signature(for: $0).derRepresentation }
      return [
        "status": "signed",
        "signatures": signatures.map { FlutterStandardTypedData(bytes: $0) },
      ]
    } catch let error as LAError {
      return Self.laAnswer(error)
    } catch {
      let ns = error as NSError
      if ns.domain == LAError.errorDomain, let code = LAError.Code(rawValue: ns.code) {
        return Self.laAnswer(LAError(code))
      }
      if ns.domain == TKError.errorDomain, ns.code == TKError.Code.canceledByUser.rawValue {
        return ["status": "cancelled"]
      }
      if Self.keyLost(error) {
        return Self.status("invalidated", "the device key can no longer sign: \(Self.describe(error))")
      }
      return Self.status("failed", Self.describe(error))
    }
  }

  /// Errors that mean the Secure Enclave key is gone or can never be used again (its
  /// access control was invalidated, e.g. the passcode was removed). The caller has
  /// already passed the prompt, so these are not a cancelled or failed unlock. Kept
  /// narrow on purpose: `invalidated` makes the app wipe the identity for good, so a
  /// possibly temporary error (auth failure, CoreCrypto) stays `failed` and can be retried.
  private static func keyLost(_ error: Error) -> Bool {
    let ns = error as NSError
    if ns.domain == NSOSStatusErrorDomain {
      return ns.code == Int(errSecItemNotFound)
    }
    if ns.domain == TKError.errorDomain {
      return ns.code == TKError.Code.objectNotFound.rawValue
    }
    return false
  }

  // MARK: - Wrapping

  /// `0x01 || nonce(12) || ciphertext || tag(16)` (CryptoKit `AES.GCM` combined form),
  /// the same format as macOS.
  private static let wrapVersion: UInt8 = 1

  private func wrapKey(create: Bool) throws -> SymmetricKey? {
    if let raw = try keychain.read(Self.wrapAccount) {
      return SymmetricKey(data: raw)
    }
    guard create else { return nil }
    let key = SymmetricKey(size: .bits256)
    try keychain.write(Self.wrapAccount, key.withUnsafeBytes { Data($0) })
    return key
  }

  private func wrap(_ plaintext: Data) -> [String: Any] {
    if let failed = checkInstall() { return failed }
    do {
      guard let key = try wrapKey(create: true), let sealed = try AES.GCM.seal(plaintext, using: key).combined
      else {
        return Self.status("failed", "could not seal")
      }
      return [
        "status": "ok",
        "bytes": FlutterStandardTypedData(bytes: Data([Self.wrapVersion]) + sealed),
      ]
    } catch {
      return Self.status("failed", Self.describe(error))
    }
  }

  private func unwrap(_ wrapped: Data) -> [String: Any] {
    if let failed = checkInstall() { return failed }
    guard wrapped.count >= 1 + 12 + 16, wrapped.first == Self.wrapVersion else {
      return Self.status("failed", "not a wrapped item")
    }
    do {
      // No wrapping key: whatever was wrapped with the old one can never be read again.
      guard let key = try wrapKey(create: false) else {
        return Self.status("invalidated", "the wrapping key is gone")
      }
      let box = try AES.GCM.SealedBox(combined: wrapped.dropFirst())
      let plain = try AES.GCM.open(box, using: key)
      return ["status": "ok", "bytes": FlutterStandardTypedData(bytes: plain)]
    } catch CryptoKitError.authenticationFailure {
      return Self.status("invalidated", "the item does not open with this device's wrapping key")
    } catch {
      return Self.status("failed", Self.describe(error))
    }
  }

  // MARK: - Unlock

  /// One LocalAuthentication prompt (Face ID / Touch ID, falling back to the device
  /// passcode). On success the evaluated context is handed on (for signing); otherwise
  /// nil.
  private func authenticate(
    reason: String, done: @escaping ([String: Any], LAContext?) -> Void
  ) {
    DispatchQueue.main.async {
      if self.promptOpen {
        return done(Self.status("failed", "another unlock prompt is open"), nil)
      }
      let context = LAContext()
      var canError: NSError?
      guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &canError) else {
        let answer =
          canError.flatMap { LAError.Code(rawValue: $0.code) }.map { Self.laAnswer(LAError($0)) }
          ?? Self.status("failed", "unlock is not available")
        return done(answer, nil)
      }
      self.promptOpen = true
      context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) { ok, error in
        DispatchQueue.main.async {
          self.promptOpen = false
          if ok {
            done(["status": "unlocked"], context)
          } else if let error = error as? LAError {
            done(Self.laAnswer(error), nil)
          } else {
            done(Self.status("failed", error.map(Self.describe) ?? "unlock failed"), nil)
          }
        }
      }
    }
  }

  /// `unavailable` only when this device cannot authenticate the user at all (no
  /// passcode); a prompt that cannot open now (`notInteractive`) or a lockout is
  /// `failed`.
  private static func laAnswer(_ error: LAError) -> [String: Any] {
    switch error.code {
    case .userCancel, .appCancel, .systemCancel, .userFallback:
      return ["status": "cancelled"]
    case .passcodeNotSet:
      return status("unavailable", "LAError \(error.code.rawValue)")
    default:
      return status("failed", "LAError \(error.code.rawValue)")
    }
  }

  // MARK: - Plumbing

  private func work(_ done: @escaping ([String: Any]) -> Void, _ body: @escaping () -> [String: Any]) {
    worker.async {
      let answer = body()
      DispatchQueue.main.async { done(answer) }
    }
  }

  private static func reason(_ args: [String: Any]) -> String {
    (args["reason"] as? String) ?? (args["title"] as? String) ?? "unlock Synk"
  }

  private static func status(_ status: String, _ detail: String? = nil) -> [String: Any] {
    var answer: [String: Any] = ["status": status]
    if let detail { answer["detail"] = detail }
    return answer
  }

  /// Error type and code only: never key material.
  private static func describe(_ error: Error) -> String {
    // Bridged to NSError a KeychainError is "…KeychainError 1": keep its OSStatus.
    if let keychain = error as? KeychainError { return keychain.description }
    let ns = error as NSError
    return "\(ns.domain) \(ns.code)"
  }
}

/// A Keychain error with its OSStatus.
struct KeychainError: Error, CustomStringConvertible {
  let status: OSStatus
  var description: String { "Keychain error \(status)" }
}

/// Generic-password items under one service, `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`
/// and not synchronizable: never synced to iCloud Keychain, never restored onto another
/// device, readable only while the device is unlocked.
final class Keychain {
  private static let service = "dev.synk.platform-keys"

  private func base(_ account: String) -> [String: Any] {
    [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.service,
      kSecAttrAccount as String: account,
    ]
  }

  func read(_ account: String) throws -> Data? {
    var q = base(account)
    q[kSecReturnData as String] = true
    q[kSecMatchLimit as String] = kSecMatchLimitOne
    var out: CFTypeRef?
    let status = SecItemCopyMatching(q as CFDictionary, &out)
    switch status {
    case errSecSuccess: return out as? Data
    case errSecItemNotFound: return nil
    default: throw KeychainError(status: status)
    }
  }

  func write(_ account: String, _ data: Data) throws {
    delete(account)
    var q = base(account)
    q[kSecValueData as String] = data
    q[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
    q[kSecAttrSynchronizable as String] = false
    let status = SecItemAdd(q as CFDictionary, nil)
    guard status == errSecSuccess else { throw KeychainError(status: status) }
  }

  /// Deletes the item, synchronizable or not. errSecSuccess or errSecItemNotFound when
  /// it is gone.
  @discardableResult
  func delete(_ account: String) -> OSStatus {
    var q = base(account)
    q[kSecAttrSynchronizable as String] = kSecAttrSynchronizableAny
    return SecItemDelete(q as CFDictionary)
  }
}
