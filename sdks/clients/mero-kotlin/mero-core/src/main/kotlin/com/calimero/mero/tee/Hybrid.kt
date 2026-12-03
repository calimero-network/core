package com.calimero.mero.tee

import com.calimero.mero.crypto.concat
import org.bouncycastle.crypto.digests.SHA256Digest
import org.bouncycastle.crypto.generators.HKDFBytesGenerator
import org.bouncycastle.crypto.generators.MLKEMKeyPairGenerator
import org.bouncycastle.crypto.kems.MLKEMExtractor
import org.bouncycastle.crypto.params.HKDFParameters
import org.bouncycastle.crypto.params.MLKEMKeyGenerationParameters
import org.bouncycastle.crypto.params.MLKEMParameters
import org.bouncycastle.crypto.params.MLKEMPrivateKeyParameters
import org.bouncycastle.crypto.params.MLKEMPublicKeyParameters
import java.security.SecureRandom

/*
 * The post-quantum half of a hybrid sealed handshake (version 4), as core's
 * `crates/sealed/src/hybrid.rs` runs it on the node — port of mero-js `src/sealed/hybrid.ts`.
 *
 *   message 1 payload   the client's ephemeral ML-KEM-1024 encapsulation key (1568 bytes)
 *   message 2 payload   session_id(16) ‖ lifetime secs (u32 BE) ‖ ML-KEM-1024 ciphertext (1568 bytes)
 *   session keys        HKDF-SHA256(salt = Noise handshake hash,
 *                                   ikm  = Noise request key ‖ Noise response key ‖ ML-KEM secret,
 *                                   info = MIX_LABEL ‖ " request" / " response")
 *
 * The keys stay secret while either X25519 or ML-KEM holds. ML-KEM is BouncyCastle's lightweight
 * API, as the rest of the channel, so it runs from minSdk 24.
 *
 * Spec: https://calimero-network.github.io/core/protocol/encryption/#in-transit
 */

/**
 * Whether a session's keys also come from an ML-KEM-1024 exchange, so a handshake recorded now
 * stays closed to a quantum computer later; core's `PostQuantum`, mero-js `postQuantum`.
 */
enum class PostQuantum {
    /** X25519 alone (handshake version 2). */
    OFF,

    /**
     * Hybrid, and classic with a node that refuses it (a release before the hybrid handshake
     * answers `malformed`), asked again whenever the node's transport key changes. The refusal
     * comes in the clear, so before the classic session carries anything of the caller's the
     * client asks the node inside it whether it has the hybrid handshake ([CAPABILITIES_HEADER]);
     * a node that says so had its refusal forged, and the request fails with
     * [DowngradeDetectedException].
     */
    PREFER,

    /** Hybrid only: a node that refuses it is not talked to. */
    REQUIRE,
}

/**
 * The response header a node with the hybrid handshake puts in the head of every sealed response:
 * a comma-separated list of its post-quantum capabilities, sealed under the session keys, so
 * nobody on the path adds or strips it; core's `hybrid::CAPABILITIES_HEADER`
 * (https://calimero-network.github.io/core/protocol/networking/#downgrade-protection).
 */
const val CAPABILITIES_HEADER: String = "x-calimero-pq"

/** The [CAPABILITIES_HEADER] token of a node that answers the hybrid handshake. */
const val HANDSHAKE_CAPABILITY: String = "handshake"

/** The handshake version byte of a hybrid session (Noise NK + ML-KEM-1024). */
internal const val HYBRID_VERSION = 4

/** The prologue of a hybrid handshake: a classic transcript never yields hybrid keys. */
internal val HYBRID_PROLOGUE = "calimero/sealed-http/v2+mlkem1024".encodeToByteArray()

/** An ML-KEM-1024 encapsulation key. */
internal const val ENCAPSULATION_KEY_LEN = 1568

/** An ML-KEM-1024 ciphertext. */
internal const val CIPHERTEXT_LEN = 1568

private const val MIX_LABEL = "calimero/sealed-http/hybrid-mlkem1024/v1"

/** The client's ephemeral ML-KEM-1024 key pair, held for one handshake. */
internal class KemInitiator private constructor(
    private val secret: MLKEMPrivateKeyParameters,
    /** The encapsulation key, message 1's payload. */
    val encapsulationKey: ByteArray,
) {
    /** The shared secret in [ciphertext], message 2's trailing payload. */
    fun decapsulate(ciphertext: ByteArray): ByteArray {
        require(ciphertext.size == CIPHERTEXT_LEN) { "the ML-KEM exchange failed" }
        return MLKEMExtractor(secret).extractSecret(ciphertext)
    }

    companion object {
        fun generate(): KemInitiator {
            val generator = MLKEMKeyPairGenerator()
            generator.init(MLKEMKeyGenerationParameters(SecureRandom(), MLKEMParameters.ml_kem_1024))
            val pair = generator.generateKeyPair()
            return KemInitiator(pair.private as MLKEMPrivateKeyParameters, (pair.public as MLKEMPublicKeyParameters).encoded)
        }
    }
}

/**
 * The session's two keys from Noise's split and the ML-KEM secret, bound to the handshake hash;
 * the node derives the same.
 */
internal fun hybridMix(
    handshakeHash: ByteArray,
    request: ByteArray,
    response: ByteArray,
    kemSecret: ByteArray,
): Pair<ByteArray, ByteArray> {
    val ikm = concat(request, response, kemSecret)
    val expand = { direction: String ->
        val hkdf = HKDFBytesGenerator(SHA256Digest())
        hkdf.init(HKDFParameters(ikm, handshakeHash, (MIX_LABEL + direction).encodeToByteArray()))
        ByteArray(32).also { hkdf.generateBytes(it, 0, it.size) }
    }
    val keys = expand(" request") to expand(" response")
    ikm.fill(0)
    return keys
}
