package com.calimero.mero.crypto

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Core's hybrid vector (`fixtures/hybrid-signature-v1.json`, a copy of
 * `crates/identity/tests/fixtures/hybrid-signature-v1.json`): its signature verifies, and neither
 * half alone does.
 */
class HybridSignatureTest {
    private val vector =
        Json
            .parseToJsonElement(
                checkNotNull(javaClass.classLoader?.getResourceAsStream("fixtures/hybrid-signature-v1.json")).use { it.readBytes().decodeToString() },
            ).jsonObject

    private fun bytes(name: String) = Hex.decodeUnsized(vector.getValue(name).jsonPrimitive.content, name)

    @Test
    fun `core's hybrid signature verifies, and only with both halves`() {
        val key = bytes("publicKey")
        val message = bytes("message")
        val signature = bytes("signature")
        assertEquals(HybridSignature.SCHEME, vector.getValue("scheme").jsonPrimitive.content)
        assertEquals(HybridSignature.PUBLIC_KEY_BYTES, key.size)
        assertTrue(HybridSignature.verify(key, message, signature))
        for (at in listOf(0, 64 + 5)) {
            val bad = signature.copyOf().also { it[at] = (it[at].toInt() xor 1).toByte() }
            assertFalse("byte $at", HybridSignature.verify(key, message, bad))
        }
        assertFalse(HybridSignature.verify(key, message, signature.copyOfRange(0, 64)))
    }
}
