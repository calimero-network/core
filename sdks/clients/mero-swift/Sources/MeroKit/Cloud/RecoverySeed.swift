import CryptoKit
import Foundation

/// An organization's recovery key (core rc.9+, [Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery)):
/// an Ed25519 key whose 32-byte seed the owner keeps offline. The node stores
/// only the public half (``publicKey``); the seed signs, here and never on a
/// node, the statement that hands the organization to one account.
/// Byte-for-byte core's `calimero_identity::recovery`. (== mero-js
/// `newRecoverySeed`, `recoverySeedText`, `parseRecoverySeed`,
/// `recoveryPublicKey`, `signRecovery`.)
///
/// ```swift
/// let seed = RecoverySeed()
/// show(seed.text)  // 64 hex digits; keep it offline
/// let org = try await client.createOrg("Acme", recoveryKey: seed.publicKey)
/// // every passkey lost: sign up again, then
/// let times = try await fresh.startRecovery(org, seed: try RecoverySeed(text: written))
/// // 72 hours later
/// try await fresh.finishRecovery(org, passkey: newPasskey)
/// ```
///
/// The same seed also makes a hybrid key `ed25519+ml-dsa-65` (``hybridPublicKey``,
/// 1984 bytes) and v2 signatures (``signV2(org:account:nonce:)``, under
/// `"calimero.org-recovery.v2\0"`): an organization that stores the hybrid key
/// takes only those, one that stores the Ed25519 key takes either
/// ([Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys)).
/// ML-DSA-65 is CryptoKit's `MLDSA65` (iOS 26 / macOS 26, an SDK that has it),
/// gated as ``HybridSignature/available``: elsewhere the hybrid key and v2 are
/// `nil`, and ``CalimeroClient/startRecovery(_:seed:)`` signs v1.
public struct RecoverySeed: Sendable, Equatable {
    /// What a recovery signature covers before the organization, the account and the nonce.
    public static let domain = "calimero.org-recovery.v1\0"
    /// What a hybrid (v2) recovery signature covers before the organization, the account and the nonce.
    public static let domainV2 = "calimero.org-recovery.v2\0"
    /// HKDF's salt and info for the ML-DSA-65 seed (core's `calimero_identity::hybrid`).
    static let hybridSeedSalt = Data("calimero.hybrid-signature.v1".utf8)
    static let hybridSeedInfo = Data("ml-dsa-65".utf8)
    /// The longest nonce a recovery carries, in bytes (core's `MAX_RECOVERY_NONCE_BYTES`).
    public static let maxNonceBytes = 64

    /// The 32-byte seed.
    public let bytes: Data

    /// A new random seed.
    public init() {
        bytes = randomBytes(32)
    }

    /// A seed from its 32 bytes.
    public init(bytes: Data) throws {
        guard bytes.count == 32 else { throw AccountError.invalidInput("a recovery seed is 32 bytes") }
        self.bytes = Data(bytes)
    }

    /// A seed from its written form: 64 hex digits; `-`, whitespace and case are ignored.
    public init(text: String) throws {
        let digits = text.filter { $0 != "-" && !$0.isWhitespace }
        guard digits.count == 64, digits.allSatisfy(\.isHexDigit) else {
            throw AccountError.invalidInput("a recovery seed is 64 hex digits")
        }
        try self.init(bytes: try Hex.decode(digits.lowercased(), label: "a recovery seed", bytes: 32))
    }

    /// The seed as people write it down: 64 hex digits in eight groups of eight, joined by `-`.
    public var text: String {
        let hex = Array(Hex.encode(bytes))
        return stride(from: 0, to: hex.count, by: 8).map { String(hex[$0..<$0 + 8]) }.joined(separator: "-")
    }

    /// The seed's public key, base64url: what the organization stores
    /// (``CalimeroClient/createOrg(_:recoveryKey:)``, ``CalimeroClient/setRecoveryKey(_:publicKey:passkey:)``).
    public var publicKey: String {
        // 32 bytes always make a key (checked in `init`).
        b64url((try! Curve25519.Signing.PrivateKey(rawRepresentation: bytes)).publicKey.rawRepresentation)
    }

    /// The bytes a recovery signs: `"calimero.org-recovery.v1\0" || org || 0 || account || 0 || nonce`.
    public static func message(org: String, account: String, nonce: String) -> Data {
        Data("\(domain)\(org)\0\(account)\0\(nonce)".utf8)
    }

    /// The seed's signature (base64url) handing `org` to `account` under `nonce` (1 to 64 bytes).
    public func sign(org: String, account: String, nonce: String) throws -> String {
        try Self.checkNonce(nonce)
        let key = try Curve25519.Signing.PrivateKey(rawRepresentation: bytes)
        return b64url(try key.signature(for: Self.message(org: org, account: account, nonce: nonce)))
    }

    /// The bytes a v2 recovery signs: `"calimero.org-recovery.v2\0" || org || 0 || account || 0 || nonce`.
    public static func messageV2(org: String, account: String, nonce: String) -> Data {
        Data("\(domainV2)\(org)\0\(account)\0\(nonce)".utf8)
    }

    /// The ML-DSA-65 seed (FIPS 204's ξ) this seed makes:
    /// `HKDF-SHA256(salt = "calimero.hybrid-signature.v1", ikm = seed, info = "ml-dsa-65", L = 32)`.
    var mlDsaSeed: Data {
        HKDF<SHA256>.deriveKey(
            inputKeyMaterial: SymmetricKey(data: bytes), salt: Self.hybridSeedSalt, info: Self.hybridSeedInfo,
            outputByteCount: 32
        ).withUnsafeBytes { Data($0) }
    }

    /// The seed's hybrid public key (Ed25519's 32 bytes, then ML-DSA-65's 1952),
    /// base64url: stored instead of ``publicKey``, the organization takes only
    /// v2 signatures (a cluster on 1.0.0-rc.41, else `409 FEATURE_NOT_ACTIVE`).
    /// `nil` where ML-DSA-65 is not ``HybridSignature/available``.
    public var hybridPublicKey: String? {
        #if compiler(>=6.2)
        if #available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *) {
            guard let mlDsa = try? MLDSA65.PrivateKey(seedRepresentation: mlDsaSeed, publicKey: nil) else { return nil }
            return b64url(try! fromB64url(publicKey) + mlDsa.publicKey.rawRepresentation)
        }
        #endif
        return nil
    }

    /// The seed's hybrid (v2) signature (base64url) handing `org` to `account`
    /// under `nonce`: Ed25519 and ML-DSA-65 over ``messageV2(org:account:nonce:)``.
    /// `nil` where ML-DSA-65 is not ``HybridSignature/available``.
    public func signV2(org: String, account: String, nonce: String) throws -> String? {
        try Self.checkNonce(nonce)
        #if compiler(>=6.2)
        if #available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *) {
            let message = Self.messageV2(org: org, account: account, nonce: nonce)
            let ed = try Curve25519.Signing.PrivateKey(rawRepresentation: bytes)
            let mlDsa = try MLDSA65.PrivateKey(seedRepresentation: mlDsaSeed, publicKey: nil)
            return b64url(try ed.signature(for: message) + mlDsa.signature(for: message))
        }
        #endif
        return nil
    }

    private static func checkNonce(_ nonce: String) throws {
        let nonceBytes = nonce.utf8.count
        guard nonceBytes > 0, nonceBytes <= maxNonceBytes else {
            throw AccountError.invalidInput("a recovery nonce is 1 to \(maxNonceBytes) bytes")
        }
    }
}
