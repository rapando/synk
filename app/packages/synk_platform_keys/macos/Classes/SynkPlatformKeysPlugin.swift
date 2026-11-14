import CryptoKit
import FlutterMacOS
import Foundation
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
///   platform denies it), the approved fallback is a software P-256 key in the
///   Keychain whose use is gated by the same LocalAuthentication prompt (SPEC §5, §11).
/// - Signing: ONE `LAContext` is evaluated once (`.deviceOwnerAuthentication`) and
///   reused for every signature of the call.
/// - Wrapping key: a 256-bit AES-GCM key in the Keychain with no user presence. The
///   data-protection Keychain (`…AfterFirstUnlockThisDeviceOnly`) is used when the
///   build has the entitlement for it; ad-hoc builds fall back to the login Keychain.
/// - Unlock: the same LocalAuthentication prompt for the app lock.
///
/// Every answer is a dictionary `{status, …, detail}`; nothing is thrown to Dart. Keys,
/// signatures, and wrapped bytes are never logged.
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
      ])
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  // MARK: - Device key

  private static let deviceAccount = "device-key"
  private static let wrapAccount = "wrap-key"

  /// Stored device-key record: one kind byte, then the key.
  private enum Kind: UInt8 {
    /// CryptoKit Secure Enclave `dataRepresentation` (SE-encrypted; useless elsewhere).
    case secureEnclave = 1
    /// Fallback: software P-256 `rawRepresentation`, used only after an unlock prompt.
    case keychain = 2
  }

  private enum Loaded {
    case secureEnclave(Data)
    case keychain(P256.Signing.PrivateKey)

    var publicKey: Data? {
      switch self {
      case .secureEnclave(let blob):
        return (try? SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: blob))?
          .publicKey.x963Representation
      case .keychain(let key):
        return key.publicKey.x963Representation
      }
    }
  }

  private enum LoadResult {
    case loaded(Loaded)
    case missing
    case invalidated(String)
    case unavailable(String)
  }

  private func loadDeviceKey() -> LoadResult {
    let record: Data?
    do {
      record = try keychain.read(Self.deviceAccount)
    } catch {
      return .unavailable(Self.describe(error))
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
    case .keychain:
      guard let key = try? P256.Signing.PrivateKey(rawRepresentation: body) else {
        return .invalidated("the stored device key is damaged")
      }
      return .loaded(.keychain(key))
    case nil:
      return .invalidated("unknown device key record")
    }
  }

  private func deviceKey(create: Bool) -> [String: Any] {
    switch loadDeviceKey() {
    case .loaded(let key):
      guard let pub = key.publicKey else {
        return Self.status("unavailable", "the device key has no public key")
      }
      return ["status": "ready", "publicKey": FlutterStandardTypedData(bytes: pub)]
    case .unavailable(let why):
      return Self.status("unavailable", why)
    case .invalidated(let why):
      if !create { return Self.status("invalidated", why) }
      keychain.delete(Self.deviceAccount)
    case .missing:
      if !create { return ["status": "missing"] }
    }
    do {
      let (record, pub) = try makeDeviceKey()
      try keychain.write(Self.deviceAccount, record)
      return ["status": "ready", "publicKey": FlutterStandardTypedData(bytes: pub)]
    } catch {
      return Self.status("unavailable", "could not create the device key: \(Self.describe(error))")
    }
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
    let key = P256.Signing.PrivateKey()
    Self.log.info("device key created in the Keychain (fallback)")
    return (Data([Kind.keychain.rawValue]) + key.rawRepresentation, key.publicKey.x963Representation)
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
      case .unavailable(let why): return Self.status("unavailable", why)
      }
    }
  }

  /// Signs every message with the already-evaluated `context`; all or nothing.
  private func signAll(_ messages: [Data], context: LAContext) -> [String: Any] {
    defer { context.invalidate() }
    guard case .loaded(let loaded) = loadDeviceKey() else {
      return Self.status("invalidated", "the device key is missing")
    }
    do {
      let signatures: [Data]
      switch loaded {
      case .secureEnclave(let blob):
        let key = try SecureEnclave.P256.Signing.PrivateKey(
          dataRepresentation: blob, authenticationContext: context)
        signatures = try messages.map { try key.signature(for: $0).derRepresentation }
      case .keychain(let key):
        signatures = try messages.map { try key.signature(for: $0).derRepresentation }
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
      return Self.status(error.locked ? "unavailable" : "failed", error.description)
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
      return Self.status(error.locked ? "unavailable" : "failed", error.description)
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

  private static func laAnswer(_ error: LAError) -> [String: Any] {
    switch error.code {
    case .userCancel, .appCancel, .systemCancel, .userFallback:
      return ["status": "cancelled"]
    case .passcodeNotSet, .notInteractive, .biometryLockout, .biometryNotAvailable,
      .biometryNotEnrolled:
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
    let ns = error as NSError
    return "\(ns.domain) \(ns.code)"
  }
}

/// A Keychain error with its OSStatus.
struct KeychainError: Error, CustomStringConvertible {
  let status: OSStatus
  var locked: Bool { status == errSecInteractionNotAllowed }
  var description: String { "Keychain error \(status)" }
}

/// Generic-password items under one service. Uses the data-protection Keychain
/// (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) when the build is entitled to
/// it; an ad-hoc signed build is not (errSecMissingEntitlement), so it falls back to
/// the login Keychain, whose items are readable while the user is logged in and are
/// tied to this app's code signature.
final class Keychain {
  private static let service = "dev.synk.platform-keys"
  private lazy var dataProtection: Bool = probeDataProtection()

  private func probeDataProtection() -> Bool {
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.service,
      kSecAttrAccount as String: "probe",
      kSecUseDataProtectionKeychain as String: true,
      kSecReturnData as String: false,
    ]
    let status = SecItemCopyMatching(query as CFDictionary, nil)
    return status != errSecMissingEntitlement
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
