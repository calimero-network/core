import CryptoKit
import Foundation

/// An organization's recovery key (core rc.9+, [Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery)):
/// a hybrid key `ed25519+ml-dsa-65` (1984 bytes) made from a 32-byte seed the
/// owner keeps offline. The node stores only the public half
/// (``hybridPublicKey``); the seed signs, here and never on a node, the v2
/// statement under `"calimero.org-recovery.v2\0"` that hands the organization
/// to one account
/// ([Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys)).
/// A node refuses an Ed25519 recovery key or a v1 signature
/// (`400 POST_QUANTUM_REQUIRED`). Byte-for-byte core's
/// `calimero_identity::recovery`. (== mero-js `newRecoverySeed`,
/// `recoverySeedText`, `parseRecoverySeed`, `recoveryHybridPublicKey`,
/// `signRecoveryV2`.)
///
/// ```swift
/// let seed = RecoverySeed()
/// show(seed.text)  // 64 hex digits; keep it offline
/// let org = try await client.orgs.create(name: "Acme", recoveryKey: seed.hybridPublicKey).orgId
/// // every passkey lost: sign up again, then
/// let times = try await fresh.startRecovery(org, seed: try RecoverySeed(text: written))
/// // 72 hours later
/// try await fresh.finishRecovery(org, passkey: newPasskey)
/// ```
public struct RecoverySeed: Sendable, Equatable {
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

    /// The seed's Ed25519 key, the hybrid key's first half.
    var ed25519: Curve25519.Signing.PrivateKey {
        // 32 bytes always make a key (checked in `init`).
        try! Curve25519.Signing.PrivateKey(rawRepresentation: bytes)
    }

    /// The seed's ML-DSA-65 key, the hybrid key's second half.
    var mlDsa: MLDSA65.PrivateKey {
        // Any 32-byte seed makes a key.
        try! MLDSA65.PrivateKey(seedRepresentation: mlDsaSeed, publicKey: nil)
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
    /// base64url: what the organization stores
    /// (`orgs.create(name:recoveryKey:)`, ``CalimeroClient/setRecoveryKey(_:publicKey:passkey:)``).
    public var hybridPublicKey: String {
        b64url(ed25519.publicKey.rawRepresentation + mlDsa.publicKey.rawRepresentation)
    }

    /// The seed's hybrid (v2) signature (base64url) handing `org` to `account`
    /// under `nonce` (1 to 64 bytes): Ed25519 and ML-DSA-65 over ``messageV2(org:account:nonce:)``.
    public func signV2(org: String, account: String, nonce: String) throws -> String {
        try Self.checkNonce(nonce)
        let message = Self.messageV2(org: org, account: account, nonce: nonce)
        return b64url(try ed25519.signature(for: message) + mlDsa.signature(for: message))
    }

    private static func checkNonce(_ nonce: String) throws {
        let nonceBytes = nonce.utf8.count
        guard nonceBytes > 0, nonceBytes <= maxNonceBytes else {
            throw AccountError.invalidInput("a recovery nonce is 1 to \(maxNonceBytes) bytes")
        }
    }
}
