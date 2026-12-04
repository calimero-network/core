import CryptoKit
import Foundation

// Checking core's hybrid signature `ed25519+ml-dsa-65` (core's
// `calimero_identity::hybrid`; mero-js `src/crypto/hybrid-signature.ts`): a
// public key is the Ed25519 key (32 bytes) then the ML-DSA-65 key (1952), a
// signature the Ed25519 signature (64) then the ML-DSA-65 one (3309), both
// over the same message, and both must verify. ML-DSA-65 is CryptoKit's
// `MLDSA65` (iOS 26 / macOS 26, which MeroKit needs). Nothing is checked as
// Ed25519 alone.
//
// Spec: https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65
// The vector both sides check is core's
// `crates/identity/tests/fixtures/hybrid-signature-v1.json`.

/// The hybrid signature `ed25519+ml-dsa-65`. (== mero-js `verifyHybrid`.)
public enum HybridSignature {
    /// The scheme's name.
    public static let scheme = "ed25519+ml-dsa-65"
    /// A hybrid public key's length: Ed25519's 32 bytes, then ML-DSA-65's 1952.
    public static let publicKeyBytes = 32 + 1952
    /// A hybrid signature's length: Ed25519's 64 bytes, then ML-DSA-65's 3309.
    public static let signatureBytes = 64 + 3309

    /// Whether `signature` is both halves of `publicKey`'s signature over `message`.
    public static func verify(publicKey: Data, message: Data, signature: Data) -> Bool {
        guard publicKey.count == publicKeyBytes, signature.count == signatureBytes else { return false }
        let key = Data(publicKey)
        let sig = Data(signature)
        guard Ed25519.verify(publicKey: key.prefix(32), signature: sig.prefix(64), message: message) else {
            return false
        }
        guard let mlDsa = try? MLDSA65.PublicKey(rawRepresentation: key.suffix(from: 32)) else { return false }
        return mlDsa.isValidSignature(sig.suffix(from: 64), for: message)
    }
}
