package com.calimero.mero

import com.calimero.mero.crypto.Ed25519
import com.calimero.mero.crypto.HybridSigner
import com.calimero.mero.crypto.randomBytes
import kotlinx.serialization.Serializable

/*
 * An organization's recovery key (core 1.0.0-rc.10, [Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery); mero-js
 * `client/recovery-key.ts`): a hybrid key `ed25519+ml-dsa-65` (1984 bytes) made from a 32-byte
 * seed the owner keeps offline. The node stores only the public half; the seed signs, here and
 * never on a node, the v2 statement under `"calimero.org-recovery.v2\0"` that hands the
 * organization to one account ([Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys)).
 * A node refuses an Ed25519 recovery key or a v1 signature (`400 POST_QUANTUM_REQUIRED`).
 * Byte-for-byte core's `calimero_identity::recovery`.
 */

/** What a hybrid (v2) recovery signature covers before the organization, the account and the nonce. */
const val RECOVERY_DOMAIN_V2: String = "calimero.org-recovery.v2\u0000"

/** The longest nonce a recovery carries, in bytes (core's `MAX_RECOVERY_NONCE_BYTES`). */
const val MAX_RECOVERY_NONCE_BYTES: Int = 64

/** A new random recovery seed (32 bytes). */
fun newRecoverySeed(): ByteArray = randomBytes(Ed25519.SEED_BYTES)

/** The seed as people write it down: 64 hex digits in eight groups of eight, joined by `-`. */
fun recoverySeedText(seed: ByteArray): String {
    checkSeed(seed)
    return seed.joinToString("") { "%02x".format(it) }.chunked(8).joinToString("-")
}

/** A seed from its written form: 64 hex digits; `-`, whitespace and case are ignored. */
fun parseRecoverySeed(text: String): ByteArray {
    val digits = text.filterNot { it == '-' || it.isWhitespace() }
    require(digits.length == 64 && digits.all { it in '0'..'9' || it.lowercaseChar() in 'a'..'f' }) { "a recovery seed is 64 hex digits" }
    return ByteArray(32) { i -> digits.substring(2 * i, 2 * i + 2).toInt(16).toByte() }
}

/** The bytes a v2 recovery signs: `"calimero.org-recovery.v2\0" || org || 0 || account || 0 || nonce`. */
fun recoveryMessageV2(
    org: String,
    account: String,
    nonce: String,
): ByteArray = "$RECOVERY_DOMAIN_V2$org\u0000$account\u0000$nonce".encodeToByteArray()

/**
 * The seed's hybrid public key (Ed25519's 32 bytes, then ML-DSA-65's 1952), base64url: what the
 * organization stores (the `recoveryKey` of `client.orgs.create`).
 */
fun recoveryHybridPublicKey(seed: ByteArray): String {
    checkSeed(seed)
    return b64url(HybridSigner(seed).publicKey)
}

/** The seed's hybrid (v2) signature (base64url) handing [org] to [account] under [nonce]. */
fun signRecoveryV2(
    seed: ByteArray,
    org: String,
    account: String,
    nonce: String,
): String {
    checkSeed(seed)
    checkNonce(nonce)
    return b64url(HybridSigner(seed).sign(recoveryMessageV2(org, account, nonce)))
}

private fun checkNonce(nonce: String) {
    val n = nonce.encodeToByteArray().size
    require(n in 1..MAX_RECOVERY_NONCE_BYTES) { "a recovery nonce is 1 to $MAX_RECOVERY_NONCE_BYTES bytes" }
}

private fun checkSeed(seed: ByteArray) = require(seed.size == Ed25519.SEED_BYTES) { "a recovery seed is 32 bytes" }

/** An organization's recovery key ([OrgInfo.recovery]). */
@Serializable
data class OrgRecovery(
    /** The key, base64url: hybrid `ed25519+ml-dsa-65` (1984 bytes). */
    val publicKey: String,
    /** When the owner set it (Unix seconds). */
    val setAt: Long = 0,
    /** A recovery under way: warn every member, the owner first, who may cancel it. */
    val pending: PendingRecovery? = null,
)

/** A recovery started with the seed and not finished or cancelled yet. */
@Serializable
data class PendingRecovery(
    /** The account the organization goes to. */
    val account: String,
    val startedAt: Long = 0,
    val readyAt: Long = 0,
)

/** When a recovery started and the earliest it may finish (Unix seconds). */
@Serializable
data class RecoveryTimes(
    val startedAt: Long = 0,
    val readyAt: Long = 0,
)

/** An account recovery under way ([CalimeroClient.startAccountRecovery]): the new passkey waits until [readyAt] (Unix seconds). */
@Serializable
data class AccountRecovery(
    val accountId: String = "",
    /** The new passkey's credential id. */
    val credentialId: String = "",
    val startedAt: Long = 0,
    val readyAt: Long = 0,
)

/** What finishing a recovery answers: the organization and the owners it removed. */
@Serializable
data class RecoveryFinished(
    val org: String = "",
    val previousOwners: List<String> = emptyList(),
)
