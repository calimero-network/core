package com.calimero.mero.tee

import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.concat
import com.calimero.mero.crypto.randomBytes
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.asResponseBody
import okio.Pipe
import okio.buffer
import org.bouncycastle.crypto.kems.MLKEMGenerator
import org.bouncycastle.crypto.params.MLKEMParameters
import org.bouncycastle.crypto.params.MLKEMPublicKeyParameters
import java.security.SecureRandom
import java.util.concurrent.ConcurrentHashMap
import kotlin.concurrent.thread

internal class Answer(
    val status: Int,
    val headers: List<Pair<String, String>>,
    /** Body pieces, each sent as its own frame, [delayMs] apart. */
    val chunks: List<String>,
    val delayMs: Long = 0,
    /** Binary body pieces, sent in place of [chunks] when set. */
    val bytes: List<ByteArray>? = null,
)

internal fun ok(body: String = "{}") = Answer(200, listOf("content-type" to "application/json"), listOf(body))

/**
 * The most of a handshake a node of a release before the hybrid one reads (an identified, Noise
 * IK, handshake's length) before it answers `400 malformed` with the rest unread.
 */
internal const val OLD_NODE_HANDSHAKE_READ = 1 + 32 + 32 + 32 + 16 + 16

/**
 * Answers the Noise handshake, classic (version 2) and hybrid (version 4), with its transport
 * secret and seals its answers frame by frame, as core does, each head naming its post-quantum
 * capabilities ([CAPABILITIES_HEADER]). [classicOnly] answers as a release before the hybrid
 * handshake: a handshake longer than [OLD_NODE_HANDSHAKE_READ] is `malformed`, and no head names
 * a capability. [forgedRefusal] stands something on the path in front of a current node, answering
 * every hybrid handshake with that refusal in the clear.
 */
internal class StandInNode(
    val base: String = BASE,
    val answer: (JsonObject, String) -> Answer,
) {
    @Volatile var transport = X25519KeyPair.of()
    var handshakes = 0
    var hybridHandshakes = 0

    @Volatile var classicOnly = false

    @Volatile var forgedRefusal: String? = null
    val requests: MutableList<Pair<JsonObject, String>> = java.util.Collections.synchronizedList(mutableListOf())
    private val sessions = ConcurrentHashMap<String, Pair<ByteArray, ByteArray>>()

    val transportKey: ByteArray get() = transport.publicKey

    fun restart() {
        transport = X25519KeyPair.of()
        sessions.clear()
    }

    fun forgetSessions() = sessions.clear()

    fun handle(
        request: Request,
        body: ByteArray,
    ): Response? =
        when (request.url.toString()) {
            "$base/sealed/handshake" -> handshake(request, body)
            "$base/sealed" -> exchange(request, body)
            else -> null
        }

    @Synchronized
    private fun handshake(
        request: Request,
        body: ByteArray,
    ): Response {
        val hybrid = body[0].toInt() == HYBRID_VERSION && !classicOnly
        refused(request, body, hybrid)?.let { return it }
        handshakes += 1
        if (hybrid) hybridHandshakes += 1
        val message1 = body.copyOfRange(33, body.size)
        val state = SymmetricState()
        state.mixHash(if (hybrid) HYBRID_PROLOGUE else "calimero/sealed-http/v2".encodeToByteArray())
        state.mixHash(transport.publicKey)
        val remote = message1.copyOfRange(0, 32)
        state.mixHash(remote)
        state.mixKey(transport.dh(remote))
        val encapsulationKey = state.decryptAndHash(message1.copyOfRange(32, message1.size))
        val ephemeral = X25519KeyPair.of()
        state.mixHash(ephemeral.publicKey)
        state.mixKey(ephemeral.dh(remote))
        val sessionId = randomBytes(16)
        var payload = concat(sessionId, byteArrayOf(0, 0, 0x0e, 0x10))
        val encapsulated =
            if (hybrid) {
                MLKEMGenerator(SecureRandom())
                    .generateEncapsulated(MLKEMPublicKeyParameters(MLKEMParameters.ml_kem_1024, encapsulationKey))
            } else {
                null
            }
        if (encapsulated != null) payload = concat(payload, encapsulated.encapsulation)
        val message2 = concat(ephemeral.publicKey, state.encryptAndHash(payload))
        val split = state.split()
        sessions[Hex.encode(sessionId)] =
            if (encapsulated == null) split else hybridMix(state.handshakeHash(), split.first, split.second, encapsulated.secret)
        return FakeNet.respondBytes(request, 200, concat(byteArrayOf((if (hybrid) HYBRID_VERSION else 2).toByte()), message2), SEALED_CONTENT_TYPE)
    }

    /** The refusal a node gives the handshake in [body], or `null` when it takes it. */
    private fun refused(
        request: Request,
        body: ByteArray,
        hybrid: Boolean,
    ): Response? {
        val forged = forgedRefusal
        return when {
            forged != null && body[0].toInt() == HYBRID_VERSION -> refusal(request, 400, forged)
            classicOnly && body.size > OLD_NODE_HANDSHAKE_READ -> refusal(request, 400, "malformed")
            body[0].toInt() != 2 && !hybrid -> refusal(request, 400, "unsupported_version")
            body.size != 1 + 32 + 48 + (if (hybrid) ENCAPSULATION_KEY_LEN else 0) -> refusal(request, 400, "malformed")
            !body.copyOfRange(1, 33).contentEquals(transport.publicKey) -> refusal(request, 409, "stale_transport_key")
            else -> null
        }
    }

    private fun exchange(
        request: Request,
        envelope: ByteArray,
    ): Response {
        val header = envelope.copyOfRange(0, 25)
        val keys = sessions[Hex.encode(header.copyOfRange(1, 17))] ?: return refusal(request, 409, "unknown_session")
        val requestId = header.copyOfRange(17, 25)
        val iv = { index: Int -> concat(requestId, byteArrayOf(0, 0, 0, index.toByte())) }
        val inner = AesGcm.open(keys.first, iv(0), header, envelope.copyOfRange(25, envelope.size))
        val len = ((inner[0].toInt() and 0xff) shl 24) or ((inner[1].toInt() and 0xff) shl 16) or ((inner[2].toInt() and 0xff) shl 8) or (inner[3].toInt() and 0xff)
        val head = Json.parseToJsonElement(String(inner, 4, len)).jsonObject
        val text = String(inner, 4 + len, inner.size - 4 - len)
        requests += head to text
        val reply = answer(head, text)
        var index = 0
        val frame = { kind: Int, data: ByteArray ->
            val sealed = AesGcm.seal(keys.second, iv(index++), header, concat(byteArrayOf(kind.toByte()), data))
            concat(byteArrayOf((sealed.size ushr 24).toByte(), (sealed.size ushr 16).toByte(), (sealed.size ushr 8).toByte(), sealed.size.toByte()), sealed)
        }
        val headJson =
            buildJsonObject {
                put("status", reply.status)
                val capabilities = if (classicOnly) emptyList() else listOf(CAPABILITIES_HEADER to HANDSHAKE_CAPABILITY)
                put("headers", JsonArray((reply.headers + capabilities).map { (k, v) -> JsonArray(listOf(JsonPrimitive(k), JsonPrimitive(v))) }))
            }.toString()
        val pipe = Pipe(1 shl 20)
        val sink = pipe.sink.buffer()
        sink.write(frame(0, headJson.encodeToByteArray())).flush()
        thread {
            for (chunk in reply.bytes ?: reply.chunks.map { it.encodeToByteArray() }) {
                if (reply.delayMs > 0) Thread.sleep(reply.delayMs)
                sink.write(frame(1, chunk)).flush()
            }
            sink.write(frame(2, ByteArray(0))).flush()
            sink.close()
        }
        return Response
            .Builder()
            .request(request)
            .protocol(Protocol.HTTP_1_1)
            .code(200)
            .message("")
            .header("content-type", SEALED_CONTENT_TYPE)
            .body(pipe.source.buffer().asResponseBody(SEALED_CONTENT_TYPE.toMediaType()))
            .build()
    }

    companion object {
        const val BASE = "https://tee-node.example/node"
    }
}

internal fun refusal(
    request: Request,
    status: Int,
    code: String,
): Response = FakeNet.respond(request, status, """{"error":{"code":"$code","message":"$code"}}""")
