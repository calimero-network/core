package com.calimero.mero.tee

import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.concat
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.int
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
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Port of mero-js `src/sealed/sealed.test.ts`, pinned to core's published vectors. */
class SealedTransportTest {
    // Core's published vectors (`crates/server/src/sealed/tests.rs` and
    // `crates/tee-attestation/src/generate.rs`), repeated verbatim.
    // The envelope vectors were made under a classic (version 2) session, so their keys are
    // derived here from that handshake's transcript; the client itself only ever opens hybrid ones.
    private val transportPublicVector = "0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f20"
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

    // Core's vector for the hybrid key mix (`crates/sealed/src/hybrid.rs`,
    // `the_mix_is_the_pinned_vector`), repeated verbatim.
    private val mixRequestVector = "7c14d29f9bf84a046547af8cc548ce8c4046d9a059aed765c83dd3e7c0540db7"
    private val mixResponseVector = "fb177fa278c970ae8acc06fad3322b5a5e5cdb0624d37e23863dcd264f326cc2"

    private val vectorPrologue = "calimero/sealed-http/v2".encodeToByteArray()
    private val transportKey = Hex.decode(transportPublicVector, "transport", 32)
    private val vectorHead = SealedTransport.head("POST", "/jsonrpc", listOf("content-type" to "application/json"))
    private val anyRequest = Request.Builder().url("https://tee-node.example/node/jsonrpc").build()

    /** The vector session: the keys of the vectors' handshake, with core's fixed client ephemeral key. */
    private fun vectorSession(): Session {
        val noise = NoiseInitiator.initiate(transportKey, vectorPrologue, ByteArray(32) { 0x33 })
        val reply = Hex.decodeUnsized(handshakeResponseVector, "response")
        val finished = noise.finish(reply.copyOfRange(1, reply.size))
        val lifetime = (0 until 4).fold(0L) { acc, i -> (acc shl 8) or (finished.payload[16 + i].toLong() and 0xff) }
        return sessionOf(finished.split, finished.payload.copyOfRange(0, 16), lifetime)
    }

    /** A hybrid handshake with a stand-in node: what the client sent, and the node's reply. */
    private fun hybridExchange(): Triple<NoiseInitiator, KemInitiator, ByteArray> {
        val node = StandInNode { _, _ -> ok() }
        val kem = KemInitiator.generate()
        val noise = NoiseInitiator.initiate(node.transportKey, HYBRID_PROLOGUE, payload = kem.encapsulationKey)
        val body = concat(byteArrayOf(HYBRID_VERSION.toByte()), node.transportKey, noise.message1)
        val request =
            Request
                .Builder()
                .url("$base$HANDSHAKE_PATH")
                .post(body.toRequestBody())
                .build()
        val reply = checkNotNull(node.handle(request, body)).use { it.body!!.bytes() }
        return Triple(noise, kem, reply)
    }

    private fun streamOf(bytes: ByteArray): Response = FakeNet.respondBytes(anyRequest, 200, bytes, SEALED_CONTENT_TYPE)

    // ---- wire format -------------------------------------------------------------------------

    @Test
    fun `seals a request under the session exactly as the node expects`() {
        val session = vectorSession()
        assertEquals(sealedRequestVector, Hex.encode(sealRequest(session, vectorHead, "{}".encodeToByteArray()).envelope))
    }

    @Test
    fun `opens the frames of a response the node sealed`() {
        val session = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        val response =
            openResponse(streamOf(Hex.decodeUnsized(sealedResponseVector, "r")), session.responseKey, sealed.header, sealed.requestId, anyRequest)
        assertEquals(200, response.code)
        assertEquals("application/json", response.header("content-type"))
        assertEquals("""{"ok":true}""", response.body!!.string())
    }

    @Test
    fun `refuses a handshake reply from anyone but the attested node`() {
        val (noise, kem, reply) = hybridExchange()
        reply[reply.size - 1] = (reply.last().toInt() xor 1).toByte()
        assertRefuses("did not come from the attested node") { sessionFrom(noise, reply, kem) }
    }

    @Test
    fun `opens a session from the hybrid reply, and refuses a classic (version 2) one`() {
        val (noise, kem, reply) = hybridExchange()
        val classic = reply.copyOf().also { it[0] = 2 }
        assertRefuses("malformed") { sessionFrom(noise, classic, kem) }
        val (again, kemAgain, hybrid) = hybridExchange()
        assertEquals(32, sessionFrom(again, hybrid, kemAgain).requestKey.size)
    }

    @Test
    fun `refuses a response frame that anyone but the node sealed`() {
        val session = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        val forged = Hex.decodeUnsized(sealedResponseVector, "r")
        forged[forged.size - 1] = (forged.last().toInt() xor 1).toByte()
        val response = openResponse(streamOf(forged), session.responseKey, sealed.header, sealed.requestId, anyRequest)
        assertRefuses("did not open") { response.body!!.string() }
    }

    @Test
    fun `notices a response cut short before its end frame`() {
        val session = vectorSession()
        val sealed = sealRequest(session, vectorHead, ByteArray(0))
        val whole = Hex.decodeUnsized(sealedResponseVector, "r")
        val endFrame = 4 + 1 + 16
        val response = openResponse(streamOf(whole.copyOfRange(0, whole.size - endFrame)), session.responseKey, sealed.header, sealed.requestId, anyRequest)
        assertRefuses("cut short") { response.body!!.string() }
    }

    @Test
    fun `refuses a frame larger than the node ever sends, before buffering it`() {
        val session = vectorSession()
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

    @Test
    fun `mixes the hybrid session keys exactly as the node does`() {
        val (request, response) = hybridMix(ByteArray(32) { it.toByte() }, ByteArray(32) { 0x11 }, ByteArray(32) { 0x22 }, ByteArray(32) { 0x33 })
        assertEquals(mixRequestVector, Hex.encode(request))
        assertEquals(mixResponseVector, Hex.encode(response))
    }

    // ---- a stand-in node ---------------------------------------------------------------------

    private val base = StandInNode.BASE

    private fun get(
        client: OkHttpClient,
        path: String,
    ): Response = client.newCall(Request.Builder().url("$base$path").build()).execute()

    private fun latin1(net: FakeNet) = net.bodies.joinToString("") { String(it, Charsets.ISO_8859_1) }

    // ---- SealedTransport ---------------------------------------------------------------------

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
                400 to "unsupported_version",
                400 to "post_quantum_required",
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
            assertEquals("$status $code", listOf("$base$HANDSHAKE_PATH"), net.requests.toList())
        }
    }

    /** The version byte and length of each handshake the client sent. */
    private fun handshakesSent(net: FakeNet): List<Pair<Int, Int>> =
        net.requests
            .zip(net.bodies)
            .filter { it.first.endsWith(HANDSHAKE_PATH) }
            .map { (_, body) -> body[0].toInt() to body.size }

    @Test
    fun `opens a hybrid session, and requests round trip in it`() {
        val node = StandInNode { head, body -> ok("\"${head["path"]!!.jsonPrimitive.content} $body\"") }
        val net = FakeNet(node::handle)
        val sealed = SealedTransport(base, node.transportKey, net.client)
        for (n in 1..2) {
            val request =
                Request
                    .Builder()
                    .url("$base/echo/$n")
                    .post("call $n".toRequestBody())
                    .build()
            sealed.client
                .newCall(request)
                .execute()
                .use { assertEquals("\"/echo/$n call $n\"", it.body!!.string()) }
        }
        assertEquals(1, node.handshakes)
        // version 4 ‖ transport key ‖ ephemeral ‖ (ML-KEM-1024 key, tag)
        assertEquals(listOf(4 to 1 + 32 + 32 + 1568 + 16), handshakesSent(net))
        // No probe: only the caller's requests reached the node.
        assertEquals(listOf("/echo/1", "/echo/2"), node.requests.map { it.first["path"]!!.jsonPrimitive.content })
    }

    @Test
    fun `reports a refusal of the hybrid handshake and never opens a classic session`() {
        for (code in listOf("malformed", "unsupported_version", "post_quantum_required")) {
            val node = StandInNode { _, _ -> ok() }
            node.refuseWith = code
            val net = FakeNet(node::handle)
            val sealed = SealedTransport(base, node.transportKey, net.client)
            repeat(2) {
                val error = assertRefuses("") { get(sealed.client, "/apps/x/intents") }
                assertEquals(code, (error as SealedTransportException).code)
            }
            assertEquals(code, listOf(4, 4), node.versions.toList())
            assertTrue(node.requests.isEmpty())
        }
    }

    @Test
    fun `opens no session with a node of a release before the hybrid handshake`() {
        val node = StandInNode { _, _ -> ok() }
        node.oldRelease = true
        val net = FakeNet(node::handle)
        val sealed = SealedTransport(base, node.transportKey, net.client)
        val error = assertRefuses("") { get(sealed.client, "/admin-api/health") }
        assertEquals("malformed", (error as SealedTransportException).code)
        assertEquals(listOf(4), handshakesSent(net).map { it.first })
        assertEquals(0, node.handshakes)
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
