import CryptoKit
import FlutterMacOS
import Foundation
import IOKit
import LocalAuthentication
import Security
import os

/// Synk's hardware keys on macOS (task 14; PROTOCOL §3, device-identity skill).
///
/// - Device key: a Secure Enclave P-256 key (CryptoKit) with access control
///   `.privateKeyUsage + .userPresence` (Touch ID or the login password; not bound to
///   the current biometry set, so adding a fingerprint keeps the identity). CryptoKit
///   keeps the key outside the Keychain as an SE-encrypted blob, which this plugin
///   stores as a Keychain item; that needs no keychain-access-group entitlement, so it
///   works in an ad-hoc signed build. If the Secure Enclave refuses (no SE, or the
///   platform denies it), the approved fallback is a non-extractable Keychain `SecKey`
///   (P-256, `SecKeyCreateRandomKey`, `kSecAttrIsPermanent`); its raw bytes never exist
///   in this process (SPEC §5, §11). In an entitled build it lives in the
///   data-protection Keychain with access control `WhenUnlockedThisDeviceOnly +
///   .userPresence`, so the Keychain itself demands the unlock. An ad-hoc build has no
///   data-protection Keychain (errSecMissingEntitlement), and the file-based Keychain
///   does not support `SecAccessControl` (TN3137), so there the key is non-extractable
///   in the login Keychain, usable without a prompt only by this app's code signature
///   (default ACL), and its use is gated by the LocalAuthentication prompt in app code.
/// - Signing: ONE `LAContext` is evaluated once (`.deviceOwnerAuthentication`) and
///   reused for every signature of the call.
/// - Wrapping key: a 256-bit AES-GCM key in the Keychain with no user presence. The
///   data-protection Keychain (`…AfterFirstUnlockThisDeviceOnly`) is used when the
///   build has the entitlement for it; ad-hoc builds fall back to the login Keychain.
/// - Unlock: the same LocalAuthentication prompt for the app lock.
///
/// Every answer is a dictionary `{status, …, detail}`; nothing is thrown to Dart. Keys,
/// signatures, and wrapped bytes are never logged. `unavailable` means only that this
/// Mac has no way to authenticate the user (no login password); every other problem
/// (Secure Enclave, Keychain status codes) is `failed` with its code in `detail`.
public class SynkPlatformKeysPlugin: NSObject, FlutterPlugin {
  private static let log = Logger(subsystem: "dev.synk.synk", category: "platform-keys")

  private let keychain = Keychain()
  /// Keychain and Secure Enclave work, one call at a time.
  private let worker = DispatchQueue(label: "dev.synk.platform-keys")
  /// Main thread only.
  private var promptOpen = false

  public static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(
      name: "dev.synk/platform_keys", binaryMessenger: registrar.messenger)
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
      work(reply) {
        self.keychain.delete(Self.deviceAccount)
        KeychainKey.delete()
        return ["status": "ok"]
      }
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
      // The computer name from Sharing settings; Touch ID enrolled or not.
      let biometrics = LAContext().canEvaluatePolicy(
        .deviceOwnerAuthenticationWithBiometrics, error: nil)
      reply([
        "status": "ok",
        "name": Host.current().localizedName ?? "Mac",
        "biometrics": biometrics,
        "platform": "macos",
        "stableId": Self.platformUUID(),
        "model": Self.sysctlString("hw.model"),
        "osVersion": Self.osVersion(),
      ])
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: - Stable device id

  /// IOPlatformUUID of this Mac: survives reinstalling the app and clearing its data. Empty
  /// (unknown) when it cannot be read. Never logged.
  private static func platformUUID() -> String {
    let service = IOServiceGetMatchingService(
      kIOMainPortDefault, IOServiceMatching("IOPlatformExpertDevice"))
    guard service != 0 else { return "" }
    defer { IOObjectRelease(service) }
    let value = IORegistryEntryCreateCFProperty(
      service, "IOPlatformUUID" as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue()
    return (value as? String) ?? ""
  }

  private static func sysctlString(_ name: String) -> String {
    var size = 0
    guard sysctlbyname(name, nil, &size, nil, 0) == 0, size > 0 else { return "" }
    var buffer = [CChar](repeating: 0, count: size)
    guard sysctlbyname(name, &buffer, &size, nil, 0) == 0 else { return "" }
    return String(cString: buffer)
  }

  private static func osVersion() -> String {
    let v = ProcessInfo.processInfo.operatingSystemVersion
    return "macOS \(v.majorVersion).\(v.minorVersion)"
  }

  // MARK: - Device key

  private static let deviceAccount = "device-key"
  private static let wrapAccount = "wrap-key"

  /// Stored device-key record: one kind byte, then the key.
  private enum Kind: UInt8 {
    /// CryptoKit Secure Enclave `dataRepresentation` (SE-encrypted; useless elsewhere).
    case secureEnclave = 1
    /// Old fallback: raw software P-256 bytes (security review M2). No longer created
    /// or used; a record of this kind reads as invalidated and is deleted on re-create.
    case rawKeychain = 2
    /// Fallback: a non-extractable Keychain `SecKey` (`KeychainKey`). The body is one
    /// byte: 1 = data-protection Keychain (with `.userPresence`), 0 = login Keychain.
    case keychainKey = 3
  }

  private enum Loaded {
    case secureEnclave(Data)
    /// The private key reference and its X9.63 public key.
    case keychainKey(SecKey, Data)

    var publicKey: Data? {
      switch self {
      case .secureEnclave(let blob):
        return (try? SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: blob))?
          .publicKey.x963Representation
      case .keychainKey(_, let pub):
        return pub
      }
    }
  }

  private enum LoadResult {
    case loaded(Loaded)
    case missing
    case invalidated(String)
    /// The Keychain answered with an error (detail: its status code).
    case failed(String)
  }

  /// `context`: an evaluated `LAContext` for signing; nil looks the key up without any
  /// user interaction.
  private func loadDeviceKey(context: LAContext? = nil) -> LoadResult {
    let record: Data?
    do {
      record = try keychain.read(Self.deviceAccount)
    } catch {
      return .failed("could not read the device key: \(Self.describe(error))")
    }
    guard let record, let first = record.first else { return .missing }
    let body = record.dropFirst()
    switch Kind(rawValue: first) {
    case .secureEnclave:
      // Fails when the Secure Enclave cannot open the blob (another Mac, SE reset).
      guard (try? SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: body)) != nil else {
        return .invalidated("the Secure Enclave no longer opens the device key")
      }
      return .loaded(.secureEnclave(Data(body)))
    case .rawKeychain:
      // Security review M2: a raw exportable key is never used again; re-register.
      return .invalidated("the device key is an old exportable fallback key")
    case .keychainKey:
      guard let location = body.first, location <= 1 else {
        return .invalidated("the stored device key record is damaged")
      }
      switch KeychainKey.load(dataProtection: location == 1, context: context) {
      case .success(let found?):
        return .loaded(.keychainKey(found.key, found.publicKey))
      case .success(nil):
        return .invalidated("the Keychain device key is gone")
      case .failure(let error):
        return .failed("could not read the Keychain device key: \(error.description)")
      }
    case nil:
      return .invalidated("unknown device key record")
    }
  }

  private func deviceKey(create: Bool) -> [String: Any] {
    switch loadDeviceKey() {
    case .loaded(let key):
      guard let pub = key.publicKey else {
        return Self.status("failed", "the device key has no public key")
      }
      return ["status": "ready", "publicKey": FlutterStandardTypedData(bytes: pub)]
    case .failed(let why):
      return Self.status("failed", why)
    case .invalidated(let why):
      if !create { return Self.status("invalidated", why) }
      keychain.delete(Self.deviceAccount)
      KeychainKey.delete()
    case .missing:
      if !create { return ["status": "missing"] }
    }
    let made: (record: Data, publicKey: Data)
    do {
      made = try makeDeviceKey()
    } catch {
      return Self.status("failed", "could not create the device key: \(Self.describe(error))")
    }
    do {
      try keychain.write(Self.deviceAccount, made.record)
    } catch {
      KeychainKey.delete()
      return Self.status("failed", "could not store the device key: \(Self.describe(error))")
    }
    return ["status": "ready", "publicKey": FlutterStandardTypedData(bytes: made.publicKey)]
  }

  /// A Secure Enclave key if the Mac allows it, else the Keychain fallback.
  private func makeDeviceKey() throws -> (record: Data, publicKey: Data) {
    if SecureEnclave.isAvailable {
      var error: Unmanaged<CFError>?
      if let access = SecAccessControlCreateWithFlags(
        nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        [.privateKeyUsage, .userPresence], &error)
      {
        do {
          let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
          Self.log.info("device key created in the Secure Enclave")
          return (
            Data([Kind.secureEnclave.rawValue]) + key.dataRepresentation,
            key.publicKey.x963Representation
          )
        } catch {
          Self.log.warning(
            "Secure Enclave refused the device key (\(Self.describe(error), privacy: .public)); using the Keychain fallback"
          )
        }
      } else {
        error?.release()
      }
    }
    let made = try KeychainKey.create()
    Self.log.info(
      "device key created in the Keychain (fallback, \(made.dataProtection ? "data-protection Keychain with user presence" : "login Keychain, non-extractable", privacy: .public))"
    )
    return (
      Data([Kind.keychainKey.rawValue, made.dataProtection ? 1 : 0]), made.publicKey
    )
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
    let loaded: Loaded
    switch loadDeviceKey(context: context) {
    case .loaded(let found): loaded = found
    case .failed(let why): return Self.status("failed", why)
    case .missing: return Self.status("invalidated", "the device key is missing")
    case .invalidated(let why): return Self.status("invalidated", why)
    }
    do {
      let signatures: [Data]
      switch loaded {
      case .secureEnclave(let blob):
        let key = try SecureEnclave.P256.Signing.PrivateKey(
          dataRepresentation: blob, authenticationContext: context)
        signatures = try messages.map { try key.signature(for: $0).derRepresentation }
      case .keychainKey(let key, _):
        // The SecKey was fetched with `context` (kSecUseAuthenticationContext), so a
        // `.userPresence` key signs without a second prompt.
        signatures = try messages.map { try KeychainKey.sign($0, with: key) }
      }
      return [
        "status": "signed",
        "signatures": signatures.map { FlutterStandardTypedData(bytes: $0) },
      ]
    } catch let error as LAError {
      return Self.laAnswer(error)
    } catch {
      return Self.status("failed", Self.describe(error))
    }
  }

  // MARK: - Wrapping

  /// `0x01 || nonce(12) || ciphertext || tag(16)` (CryptoKit `AES.GCM` combined form).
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
    do {
      guard let key = try wrapKey(create: true), let sealed = try AES.GCM.seal(plaintext, using: key).combined
      else {
        return Self.status("failed", "could not seal")
      }
      return [
        "status": "ok",
        "bytes": FlutterStandardTypedData(bytes: Data([Self.wrapVersion]) + sealed),
      ]
    } catch let error as KeychainError {
      return Self.status("failed", error.description)
    } catch {
      return Self.status("failed", Self.describe(error))
    }
  }

  private func unwrap(_ wrapped: Data) -> [String: Any] {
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
      return Self.status("invalidated", "the item does not open with this Mac's wrapping key")
    } catch let error as KeychainError {
      return Self.status("failed", error.description)
    } catch {
      return Self.status("failed", Self.describe(error))
    }
  }

  // MARK: - Unlock

  /// One LocalAuthentication prompt (Touch ID, Apple Watch, or the login password).
  /// On success the evaluated context is handed on (for signing); otherwise nil.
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
          ?? Self.status("unavailable", "unlock is not available")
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

  /// `unavailable` only when this Mac cannot authenticate the user at all (no login
  /// password); a prompt that cannot open now (`notInteractive`) or a lockout is
  /// `failed`.
  private static func laAnswer(_ error: LAError) -> [String: Any] {
    switch error.code {
    case .userCancel, .appCancel, .systemCancel, .userFallback:
      return ["status": "cancelled"]
    case .passcodeNotSet, .biometryNotAvailable, .biometryNotEnrolled:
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

/// Generic-password items under one service. Uses the data-protection Keychain
/// (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) when the build is entitled to
/// it; an ad-hoc signed build is not (errSecMissingEntitlement), so it falls back to
/// the login Keychain, whose items are readable while the user is logged in and are
/// tied to this app's code signature.
final class Keychain {
  private static let service = "dev.synk.platform-keys"
  private static let log = Logger(subsystem: "dev.synk.synk", category: "platform-keys")
  private lazy var dataProtection: Bool = probeDataProtection()

  /// Whether this build may use the data-protection Keychain, found with a write: a
  /// read cannot tell. In an ad-hoc build on macOS 27 (sandboxed or not) a
  /// data-protection `SecItemCopyMatching` answers errSecItemNotFound (-25300) and
  /// only `SecItemAdd` answers errSecMissingEntitlement (-34018); a read probe made
  /// v0.3.0 store the device key there and fail Set up (SPEC §11).
  private func probeDataProtection() -> Bool {
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.service,
      kSecAttrAccount as String: "probe",
      kSecUseDataProtectionKeychain as String: true,
    ]
    var add = query
    add[kSecValueData as String] = Data([0])
    add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    let status = SecItemAdd(add as CFDictionary, nil)
    if status == errSecSuccess || status == errSecDuplicateItem {
      SecItemDelete(query as CFDictionary)
    }
    let entitled = status != errSecMissingEntitlement
    Self.log.info(
      "keychain in use: \(entitled ? "data-protection" : "login", privacy: .public) (probe status \(status, privacy: .public))"
    )
    return entitled
  }

  private func base(_ account: String) -> [String: Any] {
    var q: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.service,
      kSecAttrAccount as String: account,
    ]
    if dataProtection { q[kSecUseDataProtectionKeychain as String] = true }
    return q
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
    if dataProtection {
      q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    }
    let status = SecItemAdd(q as CFDictionary, nil)
    guard status == errSecSuccess else { throw KeychainError(status: status) }
  }

  func delete(_ account: String) {
    SecItemDelete(base(account) as CFDictionary)
  }
}


/// The macOS fallback device key (security review M2): a P-256 `SecKey` generated
/// inside the Keychain by `SecKeyCreateRandomKey`, permanent and non-extractable, so
/// its private bytes never reach this process and cannot be exported.
///
/// - Entitled build: data-protection Keychain, access control
///   `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `.userPresence`. Every use needs
///   Touch ID or the login password, enforced by the Keychain; the evaluated `LAContext`
///   (kSecUseAuthenticationContext) covers all signatures of one call.
/// - Ad-hoc build: the data-protection Keychain fails with errSecMissingEntitlement
///   (-34018) and the file-based Keychain has no `SecAccessControl` (TN3137), so the key
///   goes to the login Keychain with `kSecAttrIsExtractable = false`. Its default ACL
///   lets only this app's code signature use it without a prompt; another process needs
///   the user to approve it in a Keychain prompt, and even then it can only sign, never
///   copy the key. The user-presence gate is the app's own LocalAuthentication prompt.
enum KeychainKey {
  private static let tag = Data("dev.synk.platform-keys.device-key".utf8)
  private static let label = "Synk device key"

  struct Made {
    let publicKey: Data
    let dataProtection: Bool
  }

  struct Found {
    let key: SecKey
    let publicKey: Data
  }

  /// Creates the key, data-protection Keychain first. Throws on any other failure.
  static func create() throws -> Made {
    delete()
    do {
      return try create(dataProtection: true)
    } catch let error as KeychainError where error.status == errSecMissingEntitlement {
      return try create(dataProtection: false)
    }
  }

  private static func create(dataProtection: Bool) throws -> Made {
    var priv: [String: Any] = [
      kSecAttrIsPermanent as String: true,
      kSecAttrApplicationTag as String: tag,
      kSecAttrLabel as String: label,
      kSecAttrIsExtractable as String: false,
    ]
    var attrs: [String: Any] = [
      kSecAttrKeyType as String: kSecAttrKeyTypeECSECPrimeRandom,
      kSecAttrKeySizeInBits as String: 256,
      // Must be top level as well: the file-based Keychain ignores it inside
      // kSecPrivateKeyAttrs (checked: the key then exported its 97 raw bytes).
      kSecAttrIsExtractable as String: false,
    ]
    if dataProtection {
      var cfError: Unmanaged<CFError>?
      guard
        let access = SecAccessControlCreateWithFlags(
          nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .userPresence, &cfError)
      else {
        let code = cfError.map { CFErrorGetCode($0.takeRetainedValue()) } ?? -1
        throw KeychainError(status: OSStatus(truncatingIfNeeded: code))
      }
      priv[kSecAttrAccessControl as String] = access
      attrs[kSecUseDataProtectionKeychain as String] = true
    }
    attrs[kSecPrivateKeyAttrs as String] = priv
    var cfError: Unmanaged<CFError>?
    guard let key = SecKeyCreateRandomKey(attrs as CFDictionary, &cfError) else {
      let code = cfError.map { CFErrorGetCode($0.takeRetainedValue()) } ?? -1
      throw KeychainError(status: OSStatus(truncatingIfNeeded: code))
    }
    guard let pub = publicKey(of: key) else {
      delete()
      throw KeychainError(status: errSecInternalError)
    }
    return Made(publicKey: pub, dataProtection: dataProtection)
  }

  /// The stored key, nil if absent. Without `context` no prompt can appear: the lookup
  /// uses a non-interactive context.
  static func load(dataProtection: Bool, context: LAContext?) -> Result<Found?, KeychainError> {
    var q: [String: Any] = [
      kSecClass as String: kSecClassKey,
      kSecAttrKeyClass as String: kSecAttrKeyClassPrivate,
      kSecAttrApplicationTag as String: tag,
      kSecReturnRef as String: true,
      kSecMatchLimit as String: kSecMatchLimitOne,
    ]
    if dataProtection {
      q[kSecUseDataProtectionKeychain as String] = true
      let ctx = context ?? {
        let quiet = LAContext()
        quiet.interactionNotAllowed = true
        return quiet
      }()
      q[kSecUseAuthenticationContext as String] = ctx
    }
    var out: CFTypeRef?
    let status = SecItemCopyMatching(q as CFDictionary, &out)
    switch status {
    case errSecSuccess:
      guard let out, CFGetTypeID(out) == SecKeyGetTypeID() else {
        return .failure(KeychainError(status: errSecInternalError))
      }
      let key = out as! SecKey  // checked by type id above
      guard let pub = publicKey(of: key) else {
        return .failure(KeychainError(status: errSecInternalError))
      }
      return .success(Found(key: key, publicKey: pub))
    case errSecItemNotFound:
      return .success(nil)
    default:
      return .failure(KeychainError(status: status))
    }
  }

  /// ECDSA P-256 over SHA-256, DER (same encoding as CryptoKit `derRepresentation`).
  static func sign(_ message: Data, with key: SecKey) throws -> Data {
    var cfError: Unmanaged<CFError>?
    guard
      let sig = SecKeyCreateSignature(
        key, .ecdsaSignatureMessageX962SHA256, message as CFData, &cfError)
    else {
      if let error = cfError?.takeRetainedValue() {
        let ns = error as Error as NSError
        if ns.domain == LAError.errorDomain, let code = LAError.Code(rawValue: ns.code) {
          throw LAError(code)
        }
        throw ns
      }
      throw KeychainError(status: errSecInternalError)
    }
    return sig as Data
  }

  /// Removes the key from both Keychains (no prompt; deletion needs no user presence).
  static func delete() {
    for dataProtection in [true, false] {
      var q: [String: Any] = [
        kSecClass as String: kSecClassKey,
        kSecAttrApplicationTag as String: tag,
      ]
      if dataProtection { q[kSecUseDataProtectionKeychain as String] = true }
      SecItemDelete(q as CFDictionary)
    }
  }

  /// X9.63 uncompressed public key (65 bytes), as the Secure Enclave path returns.
  private static func publicKey(of key: SecKey) -> Data? {
    guard let pub = SecKeyCopyPublicKey(key),
      let raw = SecKeyCopyExternalRepresentation(pub, nil)
    else { return nil }
    return raw as Data
  }
}
