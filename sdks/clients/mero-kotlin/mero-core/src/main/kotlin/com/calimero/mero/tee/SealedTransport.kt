package com.calimero.mero.tee

import com.calimero.mero.crypto.concat
import com.calimero.mero.crypto.sha256
import com.calimero.mero.http.PlainJsonHttp
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import okhttp3.Headers
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.Interceptor
import okhttp3.MediaType
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.ResponseBody
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import okio.BufferedSource
import okio.Source
import okio.Timeout
import okio.buffer
import java.io.IOException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/*
 * Sealed transport: requests encrypted end to end to a TEE node's attested key — port of
 * mero-js `src/sealed/sealed.ts`, wire-identical with core's `crates/server/src/sealed.rs`:
 *
 *   handshake   Noise_NK_25519_AESGCM_SHA256, prologue "calimero/sealed-http/v2"
 *     request   POST /sealed/handshake      0x02 ‖ transport_pk ‖ Noise message 1
 *     response  0x02 ‖ Noise message 2 (payload = session_id(16) ‖ lifetime secs, u32 BE)
 *     keys      (req key, resp key) = Split()
 *   exchange    POST /sealed
 *     header    0x02 ‖ session_id(16) ‖ request_id (u64 BE; from 1, each used once)
 *     request   header ‖ AES-256-GCM(req key, nonce = request_id ‖ 0u32, aad = header, inner)
 *     response  frames, each u32 BE length ‖ AES-256-GCM(resp key,
 *               nonce = request_id ‖ frame index (u32 BE, from 0), aad = header, kind ‖ data)
 *               kind 0 = head (JSON), 1 = body bytes, 2 = end; no end frame = cut short
 *     inner     u32 BE head length ‖ head (JSON) ‖ body
 *
 * By default the handshake is hybrid (`Hybrid.kt`, [PostQuantum]): version 4, prologue
 * "calimero/sealed-http/v2+mlkem1024", message 1 carrying an ML-KEM-1024 encapsulation key and
 * message 2 its ciphertext after the lifetime, the session keys mixed from the split, the ML-KEM
 * secret and the handshake hash. Envelopes keep version 2. A node of a release before it answers
 * `400 malformed`, and is then spoken to classic, once a sealed `GET /health` in the classic
 * session shows its answers name no hybrid handshake ([DowngradeDetectedException] when they do).
 *
 * A node speaks plain HTTP and any TLS in front of it ends outside the enclave, at whatever
 * proxy or relay the operator runs, so everything crossing that hop (the bearer token,
 * a call's arguments, results) is readable there. Sealing encrypts it so that only the
 * attested TD can read it, and only the TD can produce a response the client accepts. The
 * session keys come from both sides' ephemeral keys, so once a session is gone (an hour at
 * most) what was sent in it cannot be opened, not even with the transport key. Responses
 * stream back frame by frame, so server-sent events are sealed too; WebSockets cannot be.
 */

/** Where a session is opened, relative to the node's base URL (nodes from 1.0.0-rc.25 on). */
const val HANDSHAKE_PATH: String = "/sealed/handshake"

/** Where sealed requests are posted, relative to the node's base URL (nodes from 1.0.0-rc.25 on). */
const val SEALED_PATH: String = "/sealed"

/** Content type of every sealed body. */
const val SEALED_CONTENT_TYPE: String = "application/vnd.calimero.sealed"

private const val VERSION = 2
private val PROLOGUE = "calimero/sealed-http/v2".encodeToByteArray()
private const val SESSION_ID_LEN = 16
private const val HEADER_LEN = 1 + SESSION_ID_LEN + 8
private const val FRAME_HEAD = 0
private const val FRAME_DATA = 1
private const val FRAME_END = 2

/**
 * The largest frame the node sends: a kind byte, at most 64 KiB of data, a tag. Anything
 * larger is refused before it is buffered, so a proxy cannot make the client hold an
 * unbounded frame it has yet to authenticate.
 */
private const val MAX_FRAME_LEN = 1 + 64 * 1024 + 16

/** Far more than the node's JSON refusal of an envelope ever is. */
private const val MAX_REFUSAL_BYTES = 64L * 1024

/** Far more than a handshake reply (69 bytes, 1637 hybrid) ever is. */
private const val MAX_HANDSHAKE_REPLY = 4096L

/** Open a new session this long before the node would drop the current one. */
private const val RENEW_BEFORE_MS = 60_000L
private const val DEFAULT_BUSY_WAIT_MS = 1_000L
private const val MAX_RETRY_AFTER_SECS = 5.0
private const val TRANSPORT_BINDING_DOMAIN = "calimero.tee-attest.transport-key.v1"
private val NULL_BODY_STATUSES = setOf(101, 204, 205, 304)

/**
 * What the client asks, inside a classic session opened after a refused hybrid handshake, before
 * anything of its caller's: a cheap route every node serves, whose sealed answer names the node's
 * [CAPABILITIES_HEADER].
 */
private const val PROBE_PATH = "/health"
private val SEALED_MEDIA = SEALED_CONTENT_TYPE.toMediaType()
private val sealedJson = Json { ignoreUnknownKeys = true }

/**
 * The node no longer holds the transport key this client attested (it restarted): attest
 * again for the current one. A [SealedTransport] given an attestation step does that itself;
 * one given fixed key bytes throws this.
 */
class StaleTransportKeyException : IOException("The node no longer holds the attested transport key; attest again for the current one")

/**
 * A node refused the hybrid handshake as a release before it does, yet its sealed answer in the
 * classic session that followed names the hybrid handshake: someone on the path forged the refusal
 * to record a session a quantum computer could open later. The classic session is dropped before
 * anything of the caller's is sent in it; core's `DowngradeDetected`
 * (https://calimero-network.github.io/core/protocol/networking/#downgrade-protection).
 */
class DowngradeDetectedException :
    IOException(
        "A refusal of the hybrid handshake was forged on the path (the node has it); the classic session it forced " +
            "was dropped unused",
    )

/**
 * The sealed transport failed: the node refused the envelope itself, before anything inside it
 * ran ([status] and the node's error [code], such as `unknown_session`, `busy`, `malformed`),
 * or the attestation or a frame did not hold ([status] null). An [IOException], so OkHttp
 * reports it as the call's failure.
 */
class SealedTransportException(
    message: String,
    /** The node's HTTP status for an envelope refusal; null for a failure on this side. */
    val status: Int? = null,
    val code: String? = null,
    /** How long the node asked to wait before retrying (`Retry-After`, at most 5 s), if it did. */
    val retryAfterMs: Long? = null,
    cause: Throwable? = null,
) : IOException(message, cause)

/**
 * What the attest endpoint puts in report data bytes `32..64` when asked to bind its transport
 * key: `SHA-256("calimero.tee-attest.transport-key.v1" ‖ inner ‖ transportKey)`. [inner] is
 * what would have been there otherwise: the expected application hash, or 32 zero bytes.
 * Mirrors core's `attest_transport_binding`.
 */
fun transportKeyBinding(
    inner: ByteArray,
    transportKey: ByteArray,
): ByteArray = sha256(concat(TRANSPORT_BINDING_DOMAIN.encodeToByteArray(), inner, transportKey))

/**
 * Seals every request to a TEE node's attested transport key — mero-js `createSealedFetch`, as
 * an OkHttp [Interceptor]. Use [client] (the given client with this interceptor in front) for
 * every request to the node. [com.calimero.mero.CalimeroClient] opens one per node it uses.
 *
 * A request for any URL outside [baseUrl] is refused rather than sent in the clear: falling
 * back to plaintext would silently undo the point of sealing.
 *
 * The transport key is either fixed bytes (a restarted node then surfaces as
 * [StaleTransportKeyException]) or a suspend step that attests and returns it — typically
 * `{ fetchAttestedKey(baseUrl, policy) }`: a restarted node is then attested again,
 * through your verifier, and the request retried once. A failed attestation is not
 * remembered: the next request attests again (mero-js keeps the failure).
 *
 * [postQuantum] chooses whether sessions also agree an ML-KEM-1024 key ([PostQuantum.PREFER]
 * unless set).
 *
 * One session serves every request, concurrent ones included, and is renewed a minute before
 * the node would drop it; a session the node no longer knows (`unknown_session`) is replaced
 * and the request sent again, which is safe because nothing inside it ran.
 *
 * The response handed back is the node's own, opened frame by frame as it streams. It is built
 * here, so OkHttp's [okhttp3.Authenticator] and redirect handling do not see it: a `401` or a
 * `3xx` inside the envelope reaches the caller as is.
 */
class SealedTransport private constructor(
    /** The node's base URL. */
    val baseUrl: String,
    private val fixedKey: ByteArray?,
    private val attest: (suspend () -> ByteArray)?,
    private val base: OkHttpClient,
    /** Whether sessions also agree an ML-KEM-1024 key. */
    val postQuantum: PostQuantum,
) : Interceptor {
    /** Seal to fixed transport key bytes: a restarted node then surfaces as [StaleTransportKeyException]. */
    constructor(
        baseUrl: String,
        transportPublicKey: ByteArray,
        httpClient: OkHttpClient = PlainJsonHttp.defaultClient(),
        postQuantum: PostQuantum = PostQuantum.PREFER,
    ) : this(baseUrl, transportPublicKey.copyOf(), null, httpClient, postQuantum)

    /** Seal to the key [transportPublicKey] attests, asked again whenever the node restarted. */
    constructor(
        baseUrl: String,
        httpClient: OkHttpClient = PlainJsonHttp.defaultClient(),
        postQuantum: PostQuantum = PostQuantum.PREFER,
        transportPublicKey: suspend () -> ByteArray,
    ) : this(baseUrl, null, transportPublicKey, httpClient, postQuantum)

    private val baseHttpUrl = baseUrl.toHttpUrl()
    private val basePath = baseHttpUrl.encodedPath.trimEnd('/')
    private val nodeUrl =
        baseHttpUrl
            .newBuilder()
            .encodedPath(basePath.ifEmpty { "/" })
            .build()
            .toString()
            .trimEnd('/')
    private val lock = Any()
    private var transportKey: ByteArray? = fixedKey
    private var session: Session? = null

    /** The node holding the current transport key refused the hybrid handshake, and said inside a classic session it has none. */
    private var classicOnly = false

    /** [httpClient] with this interceptor in front of its own. */
    val client: OkHttpClient = base.newBuilder().apply { interceptors().add(0, this@SealedTransport) }.build()

    override fun intercept(chain: Interceptor.Chain): Response {
        val request = chain.request()
        val url = request.url
        val encodedPath = url.encodedPath
        if (url.scheme != baseHttpUrl.scheme ||
            url.host != baseHttpUrl.host ||
            url.port != baseHttpUrl.port ||
            !encodedPath.startsWith("$basePath/")
        ) {
            throw SealedTransportException("Refusing to send $url outside the sealed node at $baseUrl")
        }
        val carrier =
            base
                .newBuilder()
                .connectTimeout(chain.connectTimeoutMillis().toLong(), TimeUnit.MILLISECONDS)
                .readTimeout(chain.readTimeoutMillis().toLong(), TimeUnit.MILLISECONDS)
                .writeTimeout(chain.writeTimeoutMillis().toLong(), TimeUnit.MILLISECONDS)
                .build()

        val body = request.body?.let { b -> Buffer().also { b.writeTo(it) }.readByteArray() } ?: ByteArray(0)
        val head = requestHead(request, encodedPath.removePrefix(basePath) + (url.encodedQuery?.let { "?$it" } ?: ""))

        val open = currentSession(carrier)
        val response =
            try {
                send(carrier, open, head, body, request)
            } catch (e: SealedTransportException) {
                // The node refused the envelope before running anything in it, so the request
                // can be sent again safely under a new session.
                if (e.code != "unknown_session") throw e
                send(carrier, renew(carrier, open), head, body, request)
            }
        return response
    }

    /** Forget the session (and an attested key), so the next request opens a fresh one. For tests. */
    internal fun reset() {
        synchronized(lock) {
            session = null
            if (attest != null) transportKey = null
            classicOnly = false
        }
    }

    private fun send(
        carrier: OkHttpClient,
        open: Session,
        head: JsonObject,
        body: ByteArray,
        original: Request,
    ): Response {
        val sealed = sealRequest(open, head, body)
        val response =
            carrier
                .newCall(
                    Request
                        .Builder()
                        .url("$nodeUrl$SEALED_PATH")
                        .post(sealed.envelope.toRequestBody(SEALED_MEDIA))
                        .build(),
                ).execute()
        if (response.header("content-type") != SEALED_CONTENT_TYPE) throw envelopeRefusal(response)
        return openResponse(response, open.responseKey, sealed.header, sealed.requestId, original)
    }

    private fun currentSession(carrier: OkHttpClient): Session =
        synchronized(lock) {
            val existing = session
            if (existing != null && System.currentTimeMillis() < existing.renewAt) return existing
            openSession(carrier).also { session = it }
        }

    /** Replace the session only if it is still the one found stale, so concurrent requests open one between them. */
    private fun renew(
        carrier: OkHttpClient,
        stale: Session,
    ): Session =
        synchronized(lock) {
            val existing = session
            if (existing != null && existing !== stale) return existing
            openSession(carrier).also { session = it }
        }

    private fun openSession(carrier: OkHttpClient): Session =
        try {
            handshakeAsked(carrier, key())
        } catch (e: StaleTransportKeyException) {
            if (attest == null) throw e
            // The node restarted: attest its new key. The restart may have brought a release
            // with the hybrid handshake: ask again.
            transportKey = null
            classicOnly = false
            handshakeAsked(carrier, key())
        }

    /** A handshake hybrid as [postQuantum] asks, classic with a node that refuses it under [PostQuantum.PREFER]. */
    private fun handshakeAsked(
        carrier: OkHttpClient,
        transportKey: ByteArray,
    ): Session {
        val hybrid =
            when (postQuantum) {
                PostQuantum.OFF -> false
                PostQuantum.REQUIRE -> true
                PostQuantum.PREFER -> !classicOnly
            }
        if (!hybrid) return handshake(carrier, transportKey, false)
        return try {
            handshake(carrier, transportKey, true)
        } catch (e: SealedTransportException) {
            // A release before the hybrid handshake reads at most a classic one's length and
            // answers `malformed`, or names the version it does not know.
            if (postQuantum != PostQuantum.PREFER || (e.code != "malformed" && e.code != "unsupported_version")) throw e
            val classic = handshake(carrier, transportKey, false)
            // The refusal came in the clear: ask the node, inside the session, before anything
            // of the caller's goes in it.
            if (answersHybrid(carrier, classic)) throw DowngradeDetectedException()
            classicOnly = true
            classic
        }
    }

    /**
     * Whether the node says, in the head of a sealed answer in [session], that it has the hybrid
     * handshake ([CAPABILITIES_HEADER]). Anything but a sealed answer is an error, never a node
     * of an earlier release.
     */
    private fun answersHybrid(
        carrier: OkHttpClient,
        session: Session,
    ): Boolean {
        val probe = Request.Builder().url("$nodeUrl$PROBE_PATH").build()
        send(carrier, session, head("GET", PROBE_PATH, emptyList()), ByteArray(0), probe).use { answer ->
            return answer
                .headers(CAPABILITIES_HEADER)
                .flatMap { it.split(',') }
                .any { it.trim() == HANDSHAKE_CAPABILITY }
        }
    }

    @Suppress("ThrowsCount")
    private fun key(): ByteArray {
        transportKey?.let { return it }
        val step = checkNotNull(attest)
        val attested =
            try {
                runBlocking { step() }
            } catch (e: IOException) {
                throw e
            } catch (e: Exception) {
                throw SealedTransportException(e.message ?: e.toString(), cause = e)
            }
        if (attested.size != 32) throw SealedTransportException("transportPublicKey must be 32 bytes")
        transportKey = attested
        return attested
    }

    private fun handshake(
        carrier: OkHttpClient,
        transportKey: ByteArray,
        hybrid: Boolean,
    ): Session =
        try {
            handshakeOnce(carrier, transportKey, hybrid)
        } catch (e: SealedTransportException) {
            // The node limits how fast sessions open. A refused handshake opened nothing, so
            // trying once more after the pause it asks for is safe.
            if (e.code != "busy") throw e
            Thread.sleep(e.retryAfterMs ?: DEFAULT_BUSY_WAIT_MS)
            handshakeOnce(carrier, transportKey, hybrid)
        }

    /** One handshake; [hybrid] adds the ML-KEM-1024 exchange (`Hybrid.kt`). */
    @Suppress("ThrowsCount")
    private fun handshakeOnce(
        carrier: OkHttpClient,
        transportKey: ByteArray,
        hybrid: Boolean,
    ): Session {
        if (transportKey.size != 32) throw SealedTransportException("transportPublicKey must be 32 bytes")
        val kem = if (hybrid) KemInitiator.generate() else null
        val noise =
            if (kem != null) {
                NoiseInitiator.initiate(transportKey, HYBRID_PROLOGUE, payload = kem.encapsulationKey)
            } else {
                NoiseInitiator.initiate(transportKey, PROLOGUE)
            }
        val version = if (hybrid) HYBRID_VERSION else VERSION
        val request =
            Request
                .Builder()
                .url("$nodeUrl$HANDSHAKE_PATH")
                .post(concat(byteArrayOf(version.toByte()), transportKey, noise.message1).toRequestBody(SEALED_MEDIA))
                .build()
        carrier.newCall(request).execute().use { response ->
            if (response.header("content-type") != SEALED_CONTENT_TYPE) throw envelopeRefusal(response)
            val source = response.body?.source() ?: return sessionFrom(noise, ByteArray(0), kem = kem)
            if (source.request(MAX_HANDSHAKE_REPLY + 1)) throw SealedTransportException("The handshake reply is malformed: it is too long")
            return sessionFrom(noise, source.readByteArray(), kem = kem)
        }
    }

    internal companion object {
        /** The request's head as the node reads it: `{method, path, headers: [[name, value], …]}`, names in lower case. */
        fun requestHead(
            request: Request,
            path: String,
        ): JsonObject {
            val headers = mutableListOf<Pair<String, String>>()
            request.headers.forEach { (name, value) -> headers += name.lowercase() to value }
            val contentType = request.body?.contentType()
            if (contentType != null && headers.none { it.first == "content-type" }) headers += "content-type" to contentType.toString()
            return head(request.method, path, headers)
        }

        fun head(
            method: String,
            path: String,
            headers: List<Pair<String, String>>,
        ): JsonObject =
            buildJsonObject {
                put("method", method)
                put("path", path)
                putJsonArray("headers") {
                    headers.forEach { (name, value) ->
                        add(
                            buildJsonArray {
                                add(name)
                                add(value)
                            },
                        )
                    }
                }
            }
    }
}

/** An open session: its keys, its id, and the next request id. */
internal class Session(
    val requestKey: ByteArray,
    val responseKey: ByteArray,
    private val sessionId: ByteArray,
    val renewAt: Long,
) {
    private val nextRequestId = AtomicLong(1)

    fun nextId(): Long = nextRequestId.getAndIncrement()

    fun header(requestId: Long): ByteArray {
        val header = ByteArray(HEADER_LEN)
        header[0] = VERSION.toByte()
        sessionId.copyInto(header, 1)
        for (i in 0 until 8) header[1 + SESSION_ID_LEN + i] = (requestId ushr (8 * (7 - i))).toByte()
        return header
    }
}

/**
 * Finish the handshake with the node's [reply]; [kem] holds the ML-KEM key pair of a hybrid one,
 * whose ciphertext follows the lifetime.
 */
@Suppress("ThrowsCount")
internal fun sessionFrom(
    noise: NoiseInitiator,
    reply: ByteArray,
    now: Long = System.currentTimeMillis(),
    kem: KemInitiator? = null,
): Session {
    val version = if (kem != null) HYBRID_VERSION else VERSION
    if (reply.isEmpty() || reply[0].toInt() != version) throw SealedTransportException("The handshake reply is malformed")
    val finished =
        try {
            noise.finish(reply.copyOfRange(1, reply.size))
        } catch (_: AeadException) {
            throw SealedTransportException("The handshake reply did not open: it did not come from the attested node")
        }
    val payload = finished.payload
    if (payload.size != SESSION_ID_LEN + 4 + (if (kem != null) CIPHERTEXT_LEN else 0)) {
        throw SealedTransportException("The handshake reply is malformed")
    }
    val lifetimeSecs = (0 until 4).fold(0L) { acc, i -> (acc shl 8) or (payload[SESSION_ID_LEN + i].toLong() and 0xff) }
    val keys =
        if (kem == null) {
            finished.split
        } else {
            val secret =
                try {
                    kem.decapsulate(payload.copyOfRange(SESSION_ID_LEN + 4, payload.size))
                } catch (_: IllegalArgumentException) {
                    throw SealedTransportException("The handshake reply is malformed")
                }
            hybridMix(finished.handshakeHash, finished.split.first, finished.split.second, secret).also {
                secret.fill(0)
                finished.split.first.fill(0)
                finished.split.second.fill(0)
            }
        }
    return Session(keys.first, keys.second, payload.copyOfRange(0, SESSION_ID_LEN), now + lifetimeSecs * 1000 - RENEW_BEFORE_MS)
}

internal class SealedRequest(
    val requestId: Long,
    val header: ByteArray,
    val envelope: ByteArray,
)

/** Seal one request under the session's next request id. */
internal fun sealRequest(
    session: Session,
    head: JsonObject,
    body: ByteArray,
): SealedRequest {
    val requestId = session.nextId()
    val header = session.header(requestId)
    val encoded = head.toString().encodeToByteArray()
    val inner = concat(u32be(encoded.size.toLong()), encoded, body)
    return SealedRequest(requestId, header, concat(header, AesGcm.seal(session.requestKey, frameNonce(requestId, 0), header, inner)))
}

/** `request_id ‖ index`, as the node numbers them. */
private fun frameNonce(
    requestId: Long,
    index: Int,
): ByteArray {
    val nonce = ByteArray(12)
    for (i in 0 until 8) nonce[i] = (requestId ushr (8 * (7 - i))).toByte()
    u32be(index.toLong()).copyInto(nonce, 8)
    return nonce
}

private fun u32be(value: Long): ByteArray = ByteArray(4) { i -> (value ushr (8 * (3 - i))).toByte() }

/**
 * Open a sealed response as it streams: read its head, then hand back a [Response] whose body
 * opens each frame as it arrives. A frame that does not open, arrives out of order, or a stream
 * that stops before its end frame fails the body rather than passing anything unauthenticated on.
 */
@Suppress("ThrowsCount")
internal fun openResponse(
    response: Response,
    responseKey: ByteArray,
    header: ByteArray,
    requestId: Long,
    original: Request,
): Response {
    val source = response.body?.source() ?: throw SealedTransportException("The sealed response has no body")
    val frames = FrameReader(source, responseKey, header, requestId)
    val first =
        try {
            frames.next()
        } catch (e: IOException) {
            response.close()
            throw e
        }
    if (first == null || first.first != FRAME_HEAD) {
        response.close()
        throw SealedTransportException("The sealed response is malformed")
    }
    val head =
        runCatching { sealedJson.parseToJsonElement(String(first.second, Charsets.UTF_8)) as JsonObject }.getOrNull()
            ?: run {
                response.close()
                throw SealedTransportException("The sealed response is malformed")
            }
    val status =
        (head["status"] as? JsonPrimitive)?.intOrNull ?: run {
            response.close()
            throw SealedTransportException("The sealed response is malformed")
        }
    val headers = Headers.Builder()
    (head["headers"] as? JsonArray)?.forEach { pair ->
        val p = pair as? JsonArray ?: return@forEach
        val name = (p.getOrNull(0) as? JsonPrimitive)?.content ?: return@forEach
        val value = (p.getOrNull(1) as? JsonPrimitive)?.content ?: return@forEach
        headers.addUnsafeNonAscii(name, value)
    }
    val built = headers.build()
    val mediaType = built["content-type"]?.toMediaTypeOrNull()
    val body: ResponseBody =
        if (status in NULL_BODY_STATUSES) {
            response.close()
            ByteArray(0).toResponseBody(mediaType)
        } else {
            StreamingBody(FrameSource(frames, response), mediaType)
        }
    return Response
        .Builder()
        .request(original)
        .protocol(Protocol.HTTP_1_1)
        .code(status)
        .message("")
        .headers(built)
        .body(body)
        .build()
}

private class StreamingBody(
    private val source: Source,
    private val mediaType: MediaType?,
    private val length: Long = -1,
) : ResponseBody() {
    private val buffered: BufferedSource by lazy { source.buffer() }

    override fun contentType(): MediaType? = mediaType

    override fun contentLength(): Long = length

    override fun source(): BufferedSource = buffered
}

/** Length-prefixed frames off the wire, each opened under the response key in order. */
private class FrameReader(
    private val source: BufferedSource,
    private val responseKey: ByteArray,
    private val header: ByteArray,
    private val requestId: Long,
) {
    private var index = 0

    /** The next frame as `(kind, data)`, or null when the stream ended. */
    @Suppress("ThrowsCount")
    fun next(): Pair<Int, ByteArray>? {
        if (!source.request(4)) return null
        val length = source.readInt().toLong() and 0xffffffffL
        if (length > MAX_FRAME_LEN) throw IOException("The sealed response is malformed: a frame is larger than the node sends")
        if (!source.request(length)) return null
        val sealed = source.readByteArray(length)
        val plain =
            try {
                AesGcm.open(responseKey, frameNonce(requestId, index), header, sealed)
            } catch (_: AeadException) {
                throw IOException("A sealed response frame did not open: it was not sealed by the attested node")
            }
        index += 1
        if (plain.isEmpty()) throw IOException("The sealed response is malformed")
        return (plain[0].toInt() and 0xff) to plain.copyOfRange(1, plain.size)
    }
}

/** The plaintext body: data frames in order, ending at the end frame. */
private class FrameSource(
    private val frames: FrameReader,
    private val response: Response,
) : Source {
    private val pending = Buffer()
    private var done = false

    override fun read(
        sink: Buffer,
        byteCount: Long,
    ): Long {
        while (pending.size == 0L) {
            if (done) return -1
            val frame = frames.next() ?: throw IOException("The sealed response was cut short")
            when (frame.first) {
                FRAME_DATA -> pending.write(frame.second)
                FRAME_END -> {
                    done = true
                    response.close()
                }
                else -> throw IOException("The sealed response is malformed")
            }
        }
        return pending.read(sink, minOf(byteCount, pending.size))
    }

    override fun timeout(): Timeout = Timeout.NONE

    override fun close() {
        response.close()
    }
}

/** The node's refusal of an envelope, as the exception it means. */
private fun envelopeRefusal(response: Response): IOException =
    response.use {
        var code: String? = null
        var message = "Sealed request refused: HTTP ${response.code}"
        runCatching {
            // Unauthenticated, and from whatever proxy sits in front of the node: read no more than
            // a refusal ever is, so it cannot make the client buffer an unbounded body.
            val source = response.body?.source()
            val text = source?.let { if (it.request(MAX_REFUSAL_BYTES + 1)) null else it.readUtf8() }.orEmpty()
            val error = (sealedJson.parseToJsonElement(text) as JsonObject)["error"] as? JsonObject
            code = error.string("code")
            error.string("message")?.let { message = "Sealed request refused: $it" }
        }
        // Not the node's JSON refusal — a proxy's page, most likely: the status is all that can
        // honestly be reported.
        if (code == "stale_transport_key") return StaleTransportKeyException()
        val retryAfter = response.header("retry-after")?.toDoubleOrNull()
        val retryAfterMs = retryAfter?.takeIf { it.isFinite() && it > 0 }?.let { (minOf(it, MAX_RETRY_AFTER_SECS) * 1000).toLong() }
        SealedTransportException(message, response.code, code, retryAfterMs)
    }
