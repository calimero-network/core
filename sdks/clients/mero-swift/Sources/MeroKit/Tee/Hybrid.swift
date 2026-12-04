import CryptoKit
import Foundation

// The post-quantum half of a hybrid sealed handshake (version 4), as core's
// `crates/sealed/src/hybrid.rs` runs it on the node. Port of mero-js
// `src/sealed/hybrid.ts`:
//
//   message 1 payload   the client's ephemeral ML-KEM-1024 encapsulation key (1568 bytes)
//   message 2 payload   session_id(16) ‖ lifetime secs (u32 BE) ‖ ML-KEM-1024 ciphertext (1568 bytes)
//   session keys        HKDF-SHA256(salt = Noise handshake hash,
//                                   ikm  = Noise request key ‖ Noise response key ‖ ML-KEM secret,
//                                   info = mixLabel ‖ " request" / " response")
//
// The keys stay secret while either X25519 or ML-KEM holds. This is the only
// handshake: there is no classic one to fall back to. ML-KEM-1024 is
// CryptoKit's `MLKEM1024`, which is why MeroKit needs iOS 26 / macOS 26
// (`Package.swift`) and Xcode 26 to build.
//
// Spec: https://calimero-network.github.io/core/protocol/encryption/#in-transit

/// The constants and key mix of the hybrid handshake.
enum HybridHandshake {
    /// The handshake version byte of a hybrid session (Noise NK + ML-KEM-1024).
    static let version: UInt8 = 4
    /// The prologue of a hybrid handshake: a classic transcript never yields hybrid keys.
    static let prologue = Data("calimero/sealed-http/v2+mlkem1024".utf8)
    /// An ML-KEM-1024 encapsulation key.
    static let encapsulationKeyLength = 1568
    /// An ML-KEM-1024 ciphertext.
    static let ciphertextLength = 1568
    static let mixLabel = "calimero/sealed-http/hybrid-mlkem1024/v1"

    /// The session's two keys from Noise's split and the ML-KEM secret, bound
    /// to the handshake hash; the node derives the same. (== mero-js `mix`.)
    static func mix(handshakeHash: Data, request: Data, response: Data, kemSecret: Data) -> (Data, Data) {
        let ikm = SymmetricKey(data: request + response + kemSecret)
        func expand(_ direction: String) -> Data {
            HKDF<SHA256>.deriveKey(
                inputKeyMaterial: ikm, salt: handshakeHash, info: Data((mixLabel + direction).utf8),
                outputByteCount: 32
            ).withUnsafeBytes { Data($0) }
        }
        return (expand(" request"), expand(" response"))
    }
}

/// The client's ephemeral ML-KEM-1024 key pair, held for one handshake.
/// Immutable once made, so it may cross from the transport's actor to the
/// handshake it runs.
struct KemInitiator: @unchecked Sendable {
    /// The encapsulation key, message 1's payload.
    let encapsulationKey: Data
    private let extract: (Data) throws -> Data

    /// The shared secret in `ciphertext`, message 2's trailing payload.
    func decapsulate(_ ciphertext: Data) throws -> Data {
        guard ciphertext.count == HybridHandshake.ciphertextLength else {
            throw TeeTrustError("The handshake reply is malformed")
        }
        return try extract(ciphertext)
    }

    /// A fresh key pair.
    static func generate() throws -> KemInitiator {
        let key = try MLKEM1024.PrivateKey()
        return KemInitiator(
            encapsulationKey: key.publicKey.rawRepresentation,
            extract: { ciphertext in try key.decapsulate(ciphertext).withUnsafeBytes { Data($0) } })
    }
}
