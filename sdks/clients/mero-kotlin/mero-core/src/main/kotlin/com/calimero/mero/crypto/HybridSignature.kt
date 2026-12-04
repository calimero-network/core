package com.calimero.mero.crypto

import org.bouncycastle.crypto.params.MLDSAParameters
import org.bouncycastle.crypto.params.MLDSAPublicKeyParameters
import org.bouncycastle.crypto.signers.MLDSASigner

/**
 * Checking core's hybrid signature `ed25519+ml-dsa-65` (core's `calimero_identity::hybrid`): a
 * public key is the Ed25519 key (32 bytes) then the ML-DSA-65 key (1952), a signature the Ed25519
 * signature (64) then the ML-DSA-65 one (3309), both over the same message, and both must verify.
 *
 * Spec: [Hybrid signature](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65).
 * The vector both sides check is core's `crates/identity/tests/fixtures/hybrid-signature-v1.json`.
 */
object HybridSignature {
    /** The scheme's name, as a hybrid receipt or signed manifest names it. */
    const val SCHEME = "ed25519+ml-dsa-65"

    /** A hybrid public key's length: Ed25519's 32 bytes, then ML-DSA-65's 1952. */
    const val PUBLIC_KEY_BYTES = 32 + 1952

    /** A hybrid signature's length: Ed25519's 64 bytes, then ML-DSA-65's 3309. */
    const val SIGNATURE_BYTES = 64 + 3309

    /** Whether [signature] is both halves of [publicKey]'s signature over [message]. Never throws on a bad one. */
    fun verify(
        publicKey: ByteArray,
        message: ByteArray,
        signature: ByteArray,
    ): Boolean {
        if (publicKey.size != PUBLIC_KEY_BYTES || signature.size != SIGNATURE_BYTES) return false
        if (!Ed25519.verify(publicKey.copyOfRange(0, 32), signature.copyOfRange(0, 64), message)) return false
        return try {
            val verifier = MLDSASigner()
            verifier.init(false, MLDSAPublicKeyParameters(MLDSAParameters.ml_dsa_65, publicKey.copyOfRange(32, PUBLIC_KEY_BYTES)))
            verifier.update(message, 0, message.size)
            verifier.verifySignature(signature.copyOfRange(64, SIGNATURE_BYTES))
        } catch (_: IllegalArgumentException) {
            false
        }
    }
}
