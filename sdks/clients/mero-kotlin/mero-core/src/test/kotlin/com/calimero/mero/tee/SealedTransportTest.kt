package com.calimero.mero.tee

import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.concat
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.ResponseBody.Companion.asResponseBody
import okio.Buffer
import okio.Source
import okio.Timeout
import okio.buffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private val COOKIE = "7." + "ab".repeat(32)

/** Port of mero-js `src/sealed/sealed.test.ts`, pinned to core's published vectors. */
class SealedTransportTest {
    // Core's published vectors (`crates/server/src/sealed/tests.rs` and
    // `crates/tee-attestation/src/generate.rs`), repeated verbatim.
    private val transportPublicVector = "0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f20"
    private val handshakeRequestVector =
        "020faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f207b0d47d93427f831116078" +
            "1c7c733fd89f88970aef490d8aa0ee19a4cb8a1b1461fba335b4f3e9be8a34a61900e5b4be"
    private val handshakeResponseVector =
        "02ff2ee45601ec1b67310c7790404585ae697331eee1c1f8cf2419731c1fff3e6b7d6339b7296bdc4778248f" +
            "57126a10ee5b7fb39b0cb104dcbfcaaaf44d0e6017379638a4"
    private val sealedRequestVector =
        "025555555555555555555555555555555500000000000000019fa4301264a48bdf6811cfb1d7c3dad713ede5" +
            "ea1820608358ff2779cee1605efc3d97879f24d6cf302a7877beda552ca6714ef9d5496f978fdcdde522435c" +
            "f663e4be5f60170e8eab74161a913608fe268e5352fcd3090d62e2a12c92b06b51885d43c4d83dcfe544"
    private val sealedResponseVector =
        "0000004f4873ec5a589a1e3585360440100bc00d20522fe35bac2221dcfe80341ce3069481d4794b801776f4" +
            "a76188b81887eb83cfccd2981229af48a3820df924261b3ff12d4b29340ca07c392ed4e0ee4bed0000001cfa" +
            "20a7633655179808da19e2fcbc81bc219262fc4f5406582834f549000000111426897864d7a92eec9261fe29" +
            "93415592"
    private val transportBindingVector = "30274595433e8afc5d4035e30a2b599d93caf0d470867527f13dc6af92fa12a8"

    private val prologue = "calimero/sealed-http/v2".encodeToByteArray()
    private val transportKey = Hex.decode(transportPublicVector, "transport", 32)
    private val vectorHead = SealedTransport.head("POST", "/jsonrpc", listOf("content-type" to "application/json"))
    private val anyRequest = Request.Builder().url("https://tee-node.example/node/jsonrpc").build()

    /** The vector session: the handshake with core's fixed client ephemeral key. */
    private fun vectorSession(): Pair<NoiseInitiator, Session> {
        val noise = NoiseInitiator.initiate(transportKey, prologue, ByteArray(32) { 0x33 })
        return noise to sessionFrom(noise, Hex.decodeUnsized(handshakeResponseVector, "response"))
    }

    private fun streamOf(bytes: ByteArray): Response = FakeNet.respondBytes(anyRequest, 200, bytes, SEALED_CONTENT_TYPE)

    // ---- wire format -------------------------------------------------------------------------

    @Test
    fun `opens the handshake exactly as the node expects`() {
        val (noise, _) = vectorSession()
        assertEquals(handshakeRequestVector, Hex.encode(concat(byteArrayOf(2), transportKey, noise.message1)))
    }

    @Test
    fun `seals a request under the session exactly as the node expects`() {
        val (_, session) = vectorSession()
        assertEquals(sealedRequestVector, Hex.encode(sealRequest(session, vectorHead, "{}".encodeToByteArray()).envelope))
    }

    @Test
    fun `opens the frames of a response the node sealed`() {
        val (_, session) = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        val response =
            openResponse(streamOf(Hex.decodeUnsized(sealedResponseVector, "r")), session.responseKey, sealed.header, sealed.requestId, anyRequest)
        assertEquals(200, response.code)
        assertEquals("application/json", response.header("content-type"))
        assertEquals("""{"ok":true}""", response.body!!.string())
    }

    @Test
    fun `refuses a handshake reply from anyone but the attested node`() {
        val noise = NoiseInitiator.initiate(transportKey, prologue, ByteArray(32) { 0x33 })
        val forged = Hex.decodeUnsized(handshakeResponseVector, "r")
        forged[forged.size - 1] = (forged.last().toInt() xor 1).toByte()
        assertRefuses("did not come from the attested node") { sessionFrom(noise, forged) }
    }

    @Test
    fun `refuses a response frame that anyone but the node sealed`() {
        val (_, session) = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        val forged = Hex.decodeUnsized(sealedResponseVector, "r")
        forged[forged.size - 1] = (forged.last().toInt() xor 1).toByte()
        val response = openResponse(streamOf(forged), session.responseKey, sealed.header, sealed.requestId, anyRequest)
        assertRefuses("did not open") { response.body!!.string() }
    }

    @Test
    fun `notices a response cut short before its end frame`() {
        val (_, session) = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        val whole = Hex.decodeUnsized(sealedResponseVector, "r")
        val endFrame = 4 + 1 + 16
        val response = openResponse(streamOf(whole.copyOfRange(0, whole.size - endFrame)), session.responseKey, sealed.header, sealed.requestId, anyRequest)
        assertRefuses("cut short") { response.body!!.string() }
    }

    @Test
    fun `refuses a frame larger than the node ever sends, before buffering it`() {
        val (_, session) = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        var pulled = 0
        val endless =
            object : Source {
                override fun read(
                    sink: Buffer,
                    byteCount: Long,
                ): Long {
                    pulled += 1
                    val chunk = if (pulled == 1) byteArrayOf(-1, -1, -1, -1) else ByteArray(1024)
                    sink.write(chunk)
                    return chunk.size.toLong()
                }

                override fun timeout() = Timeout.NONE

                override fun close() = Unit
            }
        val response =
            Response
                .Builder()
                .request(anyRequest)
                .protocol(Protocol.HTTP_1_1)
                .code(200)
                .message("")
                .header("content-type", SEALED_CONTENT_TYPE)
                .body(endless.buffer().asResponseBody(SEALED_CONTENT_TYPE.toMediaType()))
                .build()
        assertRefuses("larger than the node sends") { openResponse(response, session.responseKey, sealed.header, sealed.requestId, anyRequest) }
        assertTrue(pulled < 3)
    }

    @Test
    fun `computes the transport binding the node puts in its quote`() {
        assertEquals(transportBindingVector, Hex.encode(transportKeyBinding(ByteArray(32) { 0x11 }, ByteArray(32) { 0x22 })))
    }

    // ---- a stand-in node ---------------------------------------------------------------------

    private val base = StandInNode.BASE

    private fun get(
        client: OkHttpClient,
        path: String,
    ): Response = client.newCall(Request.Builder().url("$base$path").build()).execute()

    private fun latin1(net: FakeNet) = net.bodies.joinToString("") { String(it, Charsets.ISO_8859_1) }

    // ---- SealedTransport ---------------------------------------------------------------------

    private fun post(
        client: OkHttpClient,
        path: String,
        body: String,
    ): Response =
        client
            .newCall(
                Request
                    .Builder()
                    .url("$base$path")
                    .post(body.toRequestBody())
                    .build(),
            ).execute()

    private fun resendOf(head: JsonObject): String? =
        head
            .getValue("headers")
            .jsonArray
            .map { it.jsonArray }
            .firstOrNull { it[0].jsonPrimitive.content == RESEND_OF_HEADER }
            ?.get(1)
            ?.jsonPrimitive
            ?.content

    @Test
    fun `marks a resend after unknown_session with the request it repeats, and a fresh request not`() {
        val node = StandInNode { _, _ -> ok("\"done\"") }
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)

        post(sealed.client, "/admin-api/invites", "{\"n\":1}").close()
        node.forgeUnknownSessionOnce = true
        val response = post(sealed.client, "/admin-api/invites", "{\"n\":2}")

        assertEquals("\"done\"", response.body!!.string())
        assertEquals(listOf("{\"n\":1}", "{\"n\":2}", "{\"n\":2}"), node.requests.map { it.second })
        assertNull(resendOf(node.requests[0].first))
        assertNull(resendOf(node.requests[1].first))
        val proof = resendOf(node.requests[2].first)!!
        assertTrue(proof, Regex("[0-9a-f]{32}\\.2\\.[0-9a-f]{32}").matches(proof))
        assertTrue(node.resendProofHolds(proof))
        assertEquals(2, node.handshakes)

        post(sealed.client, "/admin-api/invites", "{\"n\":3}").close()
        assertNull(resendOf(node.requests[3].first))
    }

    private fun JsonObject.text(key: String) = getValue(key).jsonPrimitive.content

    private fun JsonObject.headerCount() = getValue("headers").jsonArray.size

    private fun paths(node: StandInNode) = node.requests.map { it.first.text("path") }

    @Test
    fun `renews a session from inside itself without another handshake`() {
        val node = StandInNode { _, _ -> ok() }
        // A 60 s session is due for renewal as soon as it opens, so its second request renews it.
        node.lifetimeSecs = 60
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)

        repeat(3) { get(sealed.client, "/admin-api/health").close() }

        val health = "/admin-api/health"
        assertEquals(listOf(health, RENEW_PATH, health, RENEW_PATH, health), paths(node))
        assertEquals("POST", node.requests[1].first.text("method"))
        assertEquals(0, node.requests[1].first.headerCount())
        assertEquals(1, node.handshakes)
    }

    @Test
    fun `falls back to the anonymous handshake when the renewal is refused`() {
        val node = StandInNode { _, _ -> ok("\"fine\"") }
        node.refusesRenewal = true
        node.lifetimeSecs = 60
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)

        get(sealed.client, "/admin-api/health").close()
        val response = get(sealed.client, "/admin-api/health")

        assertEquals("\"fine\"", response.body!!.string())
        val health = "/admin-api/health"
        assertEquals(listOf(health, RENEW_PATH, health), paths(node))
        assertEquals(2, node.handshakes)
    }

    @Test
    fun `falls back to the anonymous handshake when the renewal reply is garbage`() {
        val node = StandInNode { _, _ -> ok("\"fine\"") }
        node.garbageRenewal = true
        node.lifetimeSecs = 60
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)

        get(sealed.client, "/admin-api/health").close()
        val response = get(sealed.client, "/admin-api/health")

        assertEquals("\"fine\"", response.body!!.string())
        val health = "/admin-api/health"
        assertEquals(listOf(health, RENEW_PATH, health), paths(node))
        assertEquals(2, node.handshakes)
    }

    @Test
    fun `does not send a request again once its session may have lapsed`() {
        val node = StandInNode { _, _ -> ok() }
        // A session that lapses as it opens: the node keeps nothing of it by the time it
        // answers, so a resend could not be told apart from the original.
        node.lifetimeSecs = 0
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)
        node.forgeUnknownSessionOnce = true

        val error = runCatching { post(sealed.client, "/admin-api/invites", "{}") }.exceptionOrNull()

        assertTrue("$error", error is SealedTransportException && error.message!!.contains("lapsed with a request in it"))
        assertEquals(1, node.requests.size)
    }

    @Test
    fun `delivers the whole request to the node and returns its answer as a Response`() {
        val node = StandInNode { _, _ -> Answer(201, listOf("x-answer" to "yes"), listOf("{\"result\":", "42}")) }
        val net = FakeNet(node::handle)
        val sealed = SealedTransport(base, node.transportKey, net.client)

        val response =
            sealed.client
                .newCall(
                    Request
                        .Builder()
                        .url("$base/jsonrpc?x=1")
                        .header("Authorization", "Bearer secret-token")
                        .post("""{"method":"secret-call"}""".toRequestBody("application/json".toMediaType()))
                        .build(),
                ).execute()

        val (head, body) = node.requests[0]
        assertEquals("POST", head["method"]!!.jsonPrimitive.content)
        assertEquals("/jsonrpc?x=1", head["path"]!!.jsonPrimitive.content)
        val headers = (head["headers"] as JsonArray).map { (it as JsonArray).let { p -> p[0].jsonPrimitive.content to p[1].jsonPrimitive.content } }
        assertTrue(("authorization" to "Bearer secret-token") in headers)
        assertTrue(headers.any { it.first == "content-type" && it.second.startsWith("application/json") })
        assertEquals("""{"method":"secret-call"}""", body)
        assertEquals(201, response.code)
        assertEquals("yes", response.header("x-answer"))
        assertEquals(
            42,
            Json
                .parseToJsonElement(response.body!!.string())
                .jsonObject["result"]!!
                .jsonPrimitive.int,
        )

        val wire = latin1(net)
        assertFalse(wire.contains("secret-token"))
        assertFalse(wire.contains("secret-call"))
        assertFalse(wire.contains("jsonrpc"))
    }

    @Test
    fun `hands over a streamed body frame by frame, before the stream ends`() {
        val node = StandInNode { _, _ -> Answer(200, listOf("content-type" to "text/event-stream"), listOf("data: one\n\n", "data: two\n\n"), 200) }
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)
        val response =
            sealed.client
                .newCall(
                    Request
                        .Builder()
                        .url("$base/sse")
                        .header("accept", "text/event-stream")
                        .build(),
                ).execute()
        assertEquals("text/event-stream", response.header("content-type"))
        val source = response.body!!.source()
        val started = System.currentTimeMillis()
        assertEquals("data: one", source.readUtf8LineStrict())
        // The first event arrived before the second was even sent.
        assertTrue(System.currentTimeMillis() - started < 350)
        assertEquals("", source.readUtf8LineStrict())
        assertEquals("data: two", source.readUtf8LineStrict())
        assertEquals("", source.readUtf8LineStrict())
        assertTrue(source.exhausted())
    }

    @Test
    fun `opens the session at sealed handshake and sends requests to sealed`() {
        val node = StandInNode { _, _ -> ok() }
        val net = FakeNet(node::handle)
        val sealed = SealedTransport(base, node.transportKey, net.client)
        get(sealed.client, "/admin-api/health").use { assertEquals(200, it.code) }
        assertEquals("/sealed/handshake", HANDSHAKE_PATH)
        assertEquals("/sealed", SEALED_PATH)
        assertEquals(listOf("$base/sealed/handshake", "$base/sealed"), net.requests.toList())
    }

    @Test
    fun `answers a handshake cookie by sending the same handshake again with it`() {
        val node = StandInNode { _, _ -> ok() }
        node.handshakeCookie = COOKIE
        val net = FakeNet(node::handle)
        val sealed = SealedTransport(base, node.transportKey, net.client)

        get(sealed.client, "/admin-api/health").use { assertEquals(200, it.code) }

        assertEquals(listOf(null, COOKIE), node.handshakeCookies.toList())
        assertArrayEquals(net.bodies[0], net.bodies[1])
        assertEquals(listOf("$base$HANDSHAKE_PATH", "$base$HANDSHAKE_PATH", "$base$SEALED_PATH"), net.requests.toList())
    }

    @Test
    fun `falls to the busy retry when the node refuses the cookie resend`() {
        val node = StandInNode { _, _ -> ok() }
        node.handshakeCookie = COOKIE
        node.refuseCookieResend = true
        val net = FakeNet(node::handle)
        val sealed = SealedTransport(base, node.transportKey, net.client)

        get(sealed.client, "/admin-api/health").use { assertEquals(200, it.code) }

        assertEquals(listOf(null, COOKIE, null), node.handshakeCookies.toList())
        assertFalse(net.bodies[0].contentEquals(net.bodies[2]))
        assertEquals(1, node.handshakes)
    }

    @Test
    fun `never echoes a cookie of the wrong shape`() {
        for (bad in listOf("opaque-cookie", "12." + "A".repeat(64), "1".repeat(21) + "." + "a".repeat(64))) {
            val node = StandInNode { _, _ -> ok() }
            node.handshakeCookie = bad
            val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)

            get(sealed.client, "/admin-api/health").use { assertEquals(200, it.code) }

            assertEquals(listOf<String?>(null, null), node.handshakeCookies.toList())
        }
    }

    @Test
    fun `sends no cookie header when the node sent none`() {
        val node = StandInNode { _, _ -> ok() }
        val sealed = SealedTransport(base, node.transportKey, FakeNet(node::handle).client)

        get(sealed.client, "/admin-api/health").use { assertEquals(200, it.code) }

        assertEquals(listOf<String?>(null), node.handshakeCookies.toList())
    }

    @Test
    fun `reports a 404 at the handshake without trying another path`() {
        // A node from before 1.0.0-rc.25 serves no /sealed/handshake; it is not supported.
        val net = FakeNet { request, _ -> FakeNet.respond(request, 404, "Not Found", "text/plain") }
        val sealed = SealedTransport(base, transportKey, net.client)
        val error = assertRefuses("HTTP 404") { get(sealed.client, "/admin-api/health") }
        assertEquals(404, (error as SealedTransportException).status)
        assertEquals(listOf("$base$HANDSHAKE_PATH"), net.requests.toList())
    }

    @Test
    fun `reads no more of an envelope refusal than a refusal ever is`() {
        // A proxy in front of the node answers the handshake with an endless page: the client
        // reports the refusal without buffering it.
        var pulled = 0L
        val endless =
            object : Source {
                override fun read(
                    sink: Buffer,
                    byteCount: Long,
                ): Long {
                    val chunk = ByteArray(minOf(byteCount, 8192L).toInt()) { 'a'.code.toByte() }
                    pulled += chunk.size
                    if (pulled > 32L * 1024 * 1024) return -1
                    sink.write(chunk)
                    return chunk.size.toLong()
                }

                override fun timeout() = Timeout.NONE

                override fun close() = Unit
            }
        val net =
            FakeNet { request, _ ->
                Response
                    .Builder()
                    .request(request)
                    .protocol(Protocol.HTTP_1_1)
                    .code(502)
                    .message("")
                    .header("content-type", "text/html")
                    .body(endless.buffer().asResponseBody("text/html".toMediaType()))
                    .build()
            }
        val sealed = SealedTransport(base, transportKey, net.client)
        val error = assertRefuses("HTTP 502") { get(sealed.client, "/admin-api/health") }
        assertEquals(502, (error as SealedTransportException).status)
        assertTrue("read $pulled bytes", pulled < 1024L * 1024)
    }

    @Test
    fun `does not try another handshake path on any refusal`() {
        val refusals =
            listOf(
                400 to "malformed",
                403 to "sealed_required",
                403 to "forbidden",
                405 to "method_not_allowed",
                409 to "stale_transport_key",
                500 to "internal",
            )
        for ((status, code) in refusals) {
            val net = FakeNet { request, _ -> refusal(request, status, code) }
            val sealed = SealedTransport(base, transportKey, net.client)
            assertRefuses("") { get(sealed.client, "/admin-api/health") }
            assertEquals("$status", listOf("$base$HANDSHAKE_PATH"), net.requests.toList())
        }
    }

    @Test
    fun `attests again when a restarted node refuses in either envelope`() {
        for (legacy in listOf(false, true)) {
            val node = StandInNode { _, _ -> ok("\"fine\"") }
            node.legacyRefusals = legacy
            var attested = 0
            val sealed =
                SealedTransport(base, FakeNet(node::handle).client) {
                    attested += 1
                    node.transportKey
                }
            get(sealed.client, "/admin-api/health").close()
            node.restart()
            assertEquals("legacy=$legacy", "\"fine\"", get(sealed.client, "/admin-api/health").body!!.string())
            assertEquals("legacy=$legacy", 2, attested)
        }
    }

    @Test
    fun `reads a refusal in either envelope as the same exception`() {
        for (legacy in listOf(false, true)) {
            val stale = FakeNet { request, _ -> refusal(request, 409, "stale_transport_key", legacy) }
            val fixed = SealedTransport(base, transportKey, stale.client)
            val error = runCatching { get(fixed.client, "/admin-api/health") }.exceptionOrNull()
            assertTrue("legacy=$legacy: $error", error is StaleTransportKeyException)

            val malformed = FakeNet { request, _ -> refusal(request, 400, "malformed", legacy) }
            val refused = SealedTransport(base, transportKey, malformed.client)
            val refusal = assertRefuses("Sealed request refused: malformed") { get(refused.client, "/admin-api/health") }
            assertEquals("legacy=$legacy", "malformed", (refusal as SealedTransportException).code)
        }
    }

    @Test
    fun `never sends a request outside the node in the clear`() {
        val carrier = FakeNet { _, _ -> error("sent") }
        val sealed = SealedTransport(base, transportKey, carrier.client)
        assertRefuses("Refusing") { sealed.client.newCall(Request.Builder().url("https://elsewhere.example/node/jsonrpc").build()).execute() }
        assertRefuses("Refusing") { sealed.client.newCall(Request.Builder().url("https://tee-node.example/other/jsonrpc").build()).execute() }
        assertTrue(carrier.requests.isEmpty())
    }
}
