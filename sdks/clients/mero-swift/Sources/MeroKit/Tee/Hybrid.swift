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
// The keys stay secret while either X25519 or ML-KEM holds. ML-KEM-1024 is
// CryptoKit's `MLKEM1024`, which needs iOS 26 / macOS 26 and an SDK that has
// it: elsewhere a session is classic (`PostQuantum.prefer`) or refused
// (`PostQuantum.require`).
//
// Spec: https://calimero-network.github.io/core/protocol/encryption/#in-transit

/// Whether a session's keys also come from an ML-KEM-1024 exchange, so a
/// handshake recorded now stays closed to a quantum computer later. (== core's
/// `PostQuantum`, mero-js `postQuantum`.)
public enum PostQuantum: Sendable, Equatable {
    /// X25519 alone (handshake version 2).
    case off
    /// Hybrid, and classic with a node that refuses it (a release before the
    /// hybrid handshake answers `malformed`), asked again whenever the node's
    /// transport key changes; classic too where CryptoKit has no ML-KEM
    /// (before iOS 26 / macOS 26). The refusal comes in the clear, so before
    /// the classic session carries anything of the caller's the client asks
    /// the node inside it whether it has the hybrid handshake
    /// (`HybridHandshake.capabilitiesHeader`); a node that says so had its
    /// refusal forged, and the request fails with ``DowngradeDetectedError``.
    case prefer
    /// Hybrid only: a node that refuses it is not talked to, and a system
    /// without ML-KEM opens no session.
    case require
}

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
    /// The response header a node with the hybrid handshake puts in the head of
    /// every sealed response: a comma-separated list of its post-quantum
    /// capabilities, sealed under the session keys, so nobody on the path adds
    /// or strips it. (== core's `hybrid::CAPABILITIES_HEADER`; spec:
    /// https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)
    static let capabilitiesHeader = "x-calimero-pq"
    /// The `capabilitiesHeader` token of a node that answers the hybrid handshake.
    static let handshakeCapability = "handshake"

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

    /// A fresh key pair, or `nil` where CryptoKit has no ML-KEM-1024.
    static func generate() throws -> KemInitiator? {
        #if compiler(>=6.2)
        if #available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *) {
            let key = try MLKEM1024.PrivateKey()
            return KemInitiator(
                encapsulationKey: key.publicKey.rawRepresentation,
                extract: { ciphertext in try key.decapsulate(ciphertext).withUnsafeBytes { Data($0) } })
        }
        #endif
        return nil
    }
}
