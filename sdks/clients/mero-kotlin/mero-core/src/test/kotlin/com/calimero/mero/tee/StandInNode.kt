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
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.asResponseBody
import okio.Pipe
import okio.buffer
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

/** Answers the Noise handshake with its transport secret and seals its answers frame by frame, as core does. */
internal class StandInNode(
    val base: String = BASE,
    val answer: (JsonObject, String) -> Answer,
) {
    @Volatile var transport = X25519KeyPair.of()
    var handshakes = 0
    val requests: MutableList<Pair<JsonObject, String>> = java.util.Collections.synchronizedList(mutableListOf())

    /** Each request's body as bytes, in order (`requests` has it as text). */
    val bodies: MutableList<ByteArray> = java.util.Collections.synchronizedList(mutableListOf())
    private val sessions = ConcurrentHashMap<String, Pair<ByteArray, ByteArray>>()

    /** Every session's request key, forgotten or not, to check a resend's proof as the node does. */
    private val requestKeys = ConcurrentHashMap<String, ByteArray>()

    /** The session lifetime the handshake reply names, in seconds. */
    @Volatile var lifetimeSecs = 3600

    /** Refuse in the `{ error: { code, message } }` envelope nodes released before the common error shape used. */
    @Volatile var legacyRefusals = false

    /** Answer `POST /sealed/renew` with a 404, as a node from before in-session renewal does. */
    @Volatile var refusesRenewal = false

    /** Answer `POST /sealed/renew` with a 200 whose body is no handshake reply. */
    @Volatile var garbageRenewal = false

    /** Run the next request, then answer it with a forged `unknown_session`, as a relay can. */
    @Volatile var forgeUnknownSessionOnce = false

    /** Answer the first handshake `503 busy` with this cookie, and open a session only for a handshake that carries it. */
    @Volatile var handshakeCookie: String? = null

    private var challenged = false

    /** With [handshakeCookie] set, refuse the resend that carries the cookie `503 busy` too. */
    @Volatile var refuseCookieResend = false

    /** The cookie header each handshake request carried, in order, null where it had none. */
    val handshakeCookies: MutableList<String?> = java.util.Collections.synchronizedList(mutableListOf())

    val transportKey: ByteArray get() = transport.publicKey

    fun restart() {
        transport = X25519KeyPair.of()
        sessions.clear()
    }

    fun forgetSessions() = sessions.clear()

    /**
     * Whether [value] is a resend proof the node accepts: the original session id, request id
     * and the AES-GCM tag of nothing under that session's request key, as core's
     * `server::resend_proof_holds` checks it.
     */
    fun resendProofHolds(value: String): Boolean {
        val parts = value.split('.')
        if (parts.size != 3) return false
        val key = requestKeys[parts[0]] ?: return false
        val requestId = parts[1].toLongOrNull() ?: return false
        val nonce = ByteArray(12) { i -> if (i < 8) (requestId ushr (8 * (7 - i))).toByte() else 0xff.toByte() }
        val aad = concat("calimero.sealed.resend.v1\u0000".encodeToByteArray(), Hex.decode(parts[0], "session", 16))
        return runCatching { AesGcm.open(key, nonce, aad, Hex.decode(parts[2], "tag", 16)) }.isSuccess
    }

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
        val cookie = request.header(HANDSHAKE_COOKIE_HEADER)
        handshakeCookies += cookie
        if (!body.copyOfRange(1, 33).contentEquals(transport.publicKey)) return refusal(request, 409, "stale_transport_key", legacyRefusals)
        val challenge = handshakeCookie
        if (challenge != null) {
            if (cookie == null && !challenged) {
                challenged = true
                return busy(request, mapOf(HANDSHAKE_COOKIE_HEADER to challenge))
            }
            if (cookie != null && (refuseCookieResend || cookie != challenge)) return busy(request)
        }
        val reply = accept(body) ?: return refusal(request, 409, "stale_transport_key", legacyRefusals)
        handshakes += 1
        return FakeNet.respondBytes(request, 200, reply, SEALED_CONTENT_TYPE)
    }

    /** The Noise reply to a handshake request body, with its session registered; null for a stale transport key. */
    @Synchronized
    private fun accept(body: ByteArray): ByteArray? {
        if (!body.copyOfRange(1, 33).contentEquals(transport.publicKey)) return null
        val message1 = body.copyOfRange(33, body.size)
        val state = SymmetricState()
        state.mixHash("calimero/sealed-http/v2".encodeToByteArray())
        state.mixHash(transport.publicKey)
        val remote = message1.copyOfRange(0, 32)
        state.mixHash(remote)
        state.mixKey(transport.dh(remote))
        state.decryptAndHash(message1.copyOfRange(32, message1.size))
        val ephemeral = X25519KeyPair.of()
        state.mixHash(ephemeral.publicKey)
        state.mixKey(ephemeral.dh(remote))
        val sessionId = randomBytes(16)
        val lifetime = ByteArray(4) { i -> (lifetimeSecs ushr (8 * (3 - i))).toByte() }
        val message2 = concat(ephemeral.publicKey, state.encryptAndHash(concat(sessionId, lifetime)))
        val keys = state.split()
        sessions[Hex.encode(sessionId)] = keys
        requestKeys[Hex.encode(sessionId)] = keys.first
        return concat(byteArrayOf(2), message2)
    }

    private fun busy(
        request: Request,
        headers: Map<String, String> = emptyMap(),
    ): Response = FakeNet.respond(request, 503, """{"status":503,"error":"busy","message":"busy"}""", headers = headers + ("retry-after" to "0.01"))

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
        bodies += inner.copyOfRange(4 + len, inner.size)
        val reply =
            if (head["path"]?.jsonPrimitive?.content != RENEW_PATH) {
                answer(head, text)
            } else if (refusesRenewal) {
                Answer(404, emptyList(), listOf("{}"))
            } else if (garbageRenewal) {
                Answer(200, emptyList(), emptyList(), bytes = listOf("garbage".encodeToByteArray()))
            } else {
                Answer(200, emptyList(), emptyList(), bytes = listOf(accept(inner.copyOfRange(4 + len, inner.size)) ?: ByteArray(0)))
            }
        if (forgeUnknownSessionOnce) {
            forgeUnknownSessionOnce = false
            return refusal(request, 409, "unknown_session")
        }
        var index = 0
        val frame = { kind: Int, data: ByteArray ->
            val sealed = AesGcm.seal(keys.second, iv(index++), header, concat(byteArrayOf(kind.toByte()), data))
            concat(byteArrayOf((sealed.size ushr 24).toByte(), (sealed.size ushr 16).toByte(), (sealed.size ushr 8).toByte(), sealed.size.toByte()), sealed)
        }
        val headJson =
            buildJsonObject {
                put("status", reply.status)
                put("headers", JsonArray(reply.headers.map { (k, v) -> JsonArray(listOf(JsonPrimitive(k), JsonPrimitive(v))) }))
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

/** A node's refusal: the common `{ status, error, message }`, or with [legacy] the `{ error: { code, message } }` nodes released before it answer. */
internal fun refusal(
    request: Request,
    status: Int,
    code: String,
    legacy: Boolean = false,
): Response =
    FakeNet.respond(
        request,
        status,
        if (legacy) """{"error":{"code":"$code","message":"$code"}}""" else """{"status":$status,"error":"$code","message":"$code"}""",
    )
