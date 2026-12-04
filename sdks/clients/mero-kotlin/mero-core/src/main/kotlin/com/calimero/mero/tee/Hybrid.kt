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
 * The post-quantum half of the sealed handshake (version 4, the only one this client opens), as
 * core's `crates/sealed/src/hybrid.rs` runs it on the node — port of mero-js `src/sealed/hybrid.ts`.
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

/** The handshake version byte of a hybrid session (Noise NK + ML-KEM-1024). */
internal const val HYBRID_VERSION = 4

/** The prologue of a hybrid handshake: an X25519-only transcript never yields its keys. */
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
