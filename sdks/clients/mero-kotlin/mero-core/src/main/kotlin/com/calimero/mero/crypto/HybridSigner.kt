package com.calimero.mero.crypto

import org.bouncycastle.crypto.digests.SHA256Digest
import org.bouncycastle.crypto.generators.HKDFBytesGenerator
import org.bouncycastle.crypto.params.HKDFParameters
import org.bouncycastle.crypto.params.MLDSAParameters
import org.bouncycastle.crypto.params.MLDSAPrivateKeyParameters
import org.bouncycastle.crypto.params.ParametersWithRandom
import org.bouncycastle.crypto.signers.MLDSASigner
import java.security.SecureRandom

/**
 * Making core's hybrid signature `ed25519+ml-dsa-65` from a 32-byte secret `S` (core's
 * `calimero_identity::hybrid::HybridKeyPair`; mero-js `src/crypto/hybrid-signer.ts`): `S` is the
 * Ed25519 seed, and `HKDF-SHA256(salt = "calimero.hybrid-signature.v1", ikm = S, info = "ml-dsa-65", L = 32)`
 * is the ML-DSA-65 seed, which BouncyCastle expands (`MLDSAPrivateKeyParameters(params, seed)`,
 * FIPS 204's `KeyGen_internal`). [HybridSignature.verify] checks what this makes.
 *
 * Spec: [Hybrid signature](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65).
 * The vector is core's `crates/identity/tests/fixtures/hybrid-signature-v1.json`.
 */
class HybridSigner(
    secret: ByteArray,
) {
    private val seed: ByteArray
    private val mlDsa: MLDSAPrivateKeyParameters

    init {
        require(secret.size == Ed25519.SEED_BYTES) { "a hybrid secret is 32 bytes" }
        seed = secret.copyOf()
        mlDsa = MLDSAPrivateKeyParameters(MLDSAParameters.ml_dsa_65, mlDsaSeed(seed))
    }

    /** Ed25519's 32 bytes, then ML-DSA-65's 1952. */
    val publicKey: ByteArray = Ed25519.publicKey(seed) + mlDsa.publicKeyParameters.encoded

    /** Both halves' signatures over [message]: Ed25519's 64 bytes, then ML-DSA-65's 3309 (hedged). */
    fun sign(message: ByteArray): ByteArray {
        val signer = MLDSASigner()
        signer.init(true, ParametersWithRandom(mlDsa, SecureRandom()))
        signer.update(message, 0, message.size)
        return Ed25519.sign(seed, message) + signer.generateSignature()
    }

    override fun toString(): String = "HybridSigner"

    companion object {
        private val SEED_SALT = "calimero.hybrid-signature.v1".encodeToByteArray()
        private val SEED_INFO = "ml-dsa-65".encodeToByteArray()

        /** The ML-DSA-65 seed (FIPS 204's ξ) [secret] makes. */
        fun mlDsaSeed(secret: ByteArray): ByteArray {
            require(secret.size == Ed25519.SEED_BYTES) { "a hybrid secret is 32 bytes" }
            val hkdf = HKDFBytesGenerator(SHA256Digest())
            hkdf.init(HKDFParameters(secret, SEED_SALT, SEED_INFO))
            return ByteArray(32).also { hkdf.generateBytes(it, 0, it.size) }
        }
    }
}
