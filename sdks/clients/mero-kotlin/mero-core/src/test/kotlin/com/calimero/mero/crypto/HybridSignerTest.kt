package com.calimero.mero.crypto

import com.calimero.mero.b64url
import com.calimero.mero.fromB64url
import com.calimero.mero.parseRecoverySeed
import com.calimero.mero.recoveryHybridPublicKey
import com.calimero.mero.recoveryMessageV2
import com.calimero.mero.signRecoveryV2
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The hybrid key a secret makes, against core's vectors: `fixtures/hybrid-signature-v1.json` (a copy
 * of `crates/identity/tests/fixtures/hybrid-signature-v1.json`) and `fixtures/org-recovery-v2.json`
 * (a copy of `crates/identity/tests/fixtures/org-recovery-v2.json`).
 */
class HybridSignerTest {
    private fun vector(name: String) =
        Json
            .parseToJsonElement(
                checkNotNull(javaClass.classLoader?.getResourceAsStream("fixtures/$name")).use { it.readBytes().decodeToString() },
            ).jsonObject

    @Test
    fun `the secret makes core's ML-DSA seed and hybrid key, and what it signs verifies`() {
        val v = vector("hybrid-signature-v1.json")
        val hex = { name: String -> Hex.decodeUnsized(v.getValue(name).jsonPrimitive.content, name) }
        val secret = hex("secret")
        assertTrue(HybridSigner.mlDsaSeed(secret).contentEquals(hex("mlDsaSeed")))
        val signer = HybridSigner(secret)
        assertTrue(signer.publicKey.contentEquals(hex("publicKey")))
        val signature = signer.sign(hex("message"))
        assertEquals(HybridSignature.SIGNATURE_BYTES, signature.size)
        assertTrue(HybridSignature.verify(signer.publicKey, hex("message"), signature))
    }

    @Test
    fun `a recovery seed makes core's hybrid key and v2 signatures`() {
        val v = vector("org-recovery-v2.json")
        val field = { name: String -> v.getValue(name).jsonPrimitive.content }
        val seed = parseRecoverySeed(field("seedText"))
        val message = recoveryMessageV2(field("org"), field("account"), field("nonce"))
        assertEquals(field("message"), b64url(message))
        assertEquals(field("ed25519PublicKey"), b64url(Ed25519.publicKey(seed)))
        val key = recoveryHybridPublicKey(seed)
        assertEquals(field("publicKey"), key)
        assertTrue(HybridSignature.verify(fromB64url(key), message, fromB64url(field("signature"))))
        val mine = fromB64url(signRecoveryV2(seed, field("org"), field("account"), field("nonce")))
        assertTrue(HybridSignature.verify(fromB64url(key), message, mine))
        // A v1 statement (Ed25519's domain) is not what a v2 signature covers.
        val v1 = "calimero.org-recovery.v1\u0000${field("org")}\u0000${field("account")}\u0000${field("nonce")}".encodeToByteArray()
        assertFalse(HybridSignature.verify(fromB64url(key), v1, mine))
    }
}
