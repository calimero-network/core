package com.calimero.mero

import com.calimero.mero.crypto.Hex
import com.calimero.mero.http.waitOutRateLimit
import com.calimero.mero.tee.Answer
import com.calimero.mero.tee.Cluster
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.util.concurrent.atomic.AtomicInteger

/**
 * The streamed-view reader and `viewStream` over core's `stream_vectors` (`fixtures/stream-vectors.json`,
 * a copy made by `scripts/refresh-vectors.sh`), and `callWithBody`, against stand-in nodes.
 */
class StreamTest {
    private class Vector(
        val name: String,
        val wire: ByteArray,
        val ok: Boolean,
        val bytes: ByteArray?,
        val sha256: String?,
    )

    private val vectors: List<Vector> =
        Json
            .parseToJsonElement(
                checkNotNull(javaClass.classLoader?.getResourceAsStream("fixtures/stream-vectors.json")).use { it.readBytes().decodeToString() },
            ).jsonObject
            .getValue("vectors")
            .jsonArray
            .map { v ->
                val o = v.jsonObject
                val ok =
                    o
                        .getValue("ok")
                        .jsonPrimitive.content
                        .toBoolean()
                Vector(
                    o.getValue("name").jsonPrimitive.content,
                    Hex.decodeUnsized(o.getValue("wire").jsonPrimitive.content, "wire"),
                    ok,
                    o["bytes"]?.jsonPrimitive?.content?.let { Hex.decodeUnsized(it, "bytes") },
                    o["sha256"]?.jsonPrimitive?.content,
                )
            }

    private fun json(
        status: Int,
        body: String,
        vararg headers: Pair<String, String>,
    ) = Answer(status, listOf("content-type" to "application/json") + headers, listOf(body))

    private fun refused(
        status: Int,
        code: String,
        vararg headers: Pair<String, String>,
    ) = json(status, """{"error":"$code","message":"${code.lowercase()} (stand-in)"}""", *headers)

    private fun streamed(
        wire: ByteArray,
        piece: Int = 7,
    ) = Answer(200, listOf("content-type" to STREAM_CONTENT_TYPE), emptyList(), bytes = wire.toList().chunked(piece).map { it.toByteArray() })

    private fun header(
        head: JsonObject,
        name: String,
    ): String? =
        head
            .getValue("headers")
            .jsonArray
            .map { it as JsonArray }
            .firstOrNull { it[0].jsonPrimitive.content == name }
            ?.get(1)
            ?.jsonPrimitive
            ?.content

    private fun readAll(
        wire: ByteArray,
        chunk: Int,
    ): Pair<ByteArray, StreamedView> {
        val reader = StreamReader()
        val out = ArrayList<ByteArray>()
        wire.toList().chunked(chunk).forEach { out += reader.push(it.toByteArray()) }
        return out.fold(ByteArray(0)) { a, b -> a + b } to reader.finish()
    }

    private fun checkReader(
        v: Vector,
        chunk: Int,
    ) {
        val what = "${v.name} in pieces of $chunk"
        if (v.ok) {
            val (bytes, view) = readAll(v.wire, chunk)
            assertArrayEquals(what, v.bytes, bytes)
            assertEquals(what, StreamedView(v.bytes!!.size.toLong(), v.sha256!!), view)
        } else {
            val refused = runCatching { readAll(v.wire, chunk) }.exceptionOrNull()
            assertTrue("expected $what to be refused, got $refused", refused is StreamError)
        }
    }

    @Test
    fun `the reader takes or refuses every shared vector at chunk sizes 1, 7 and whole`() {
        for (v in vectors) listOf(1, 7, v.wire.size).forEach { checkReader(v, it) }
    }

    @Test
    fun `the vectors name every way a stream can be refused`() {
        assertEquals(
            setOf("bad_segment_hash", "bad_trailer", "ranged_bytes_altered", "no_trailer", "truncated_in_body", "truncated_in_record", "record_size_mismatch", "bytes_after_trailer"),
            vectors.filter { !it.ok }.map { it.name }.toSet(),
        )
    }

    @Test
    fun `the reader passes a piece on as soon as it checks out`() {
        val valid = vectors.first { it.name == "valid" }.wire
        val head = valid.size - 32 - "worldbcd".length
        val out = StreamReader().push(valid.copyOfRange(0, head))
        assertEquals(listOf("hello "), out.map { it.decodeToString() })
    }

    @Test
    fun `the reader refuses a record that is too long, not JSON, or has a bad piece`() {
        fun refused(record: String): StreamErrorCode {
            val body = record.encodeToByteArray()
            val len = byteArrayOf((body.size ushr 24).toByte(), (body.size ushr 16).toByte(), (body.size ushr 8).toByte(), body.size.toByte())
            return try {
                StreamReader().push(len + body)
                fail("expected the record to be refused: $record")
                error("unreachable")
            } catch (e: StreamError) {
                e.code
            }
        }
        val hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("not json"))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("[]"))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("""{"size":0,"pieces":[]}"""))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("""{"size":1,"pieces":[{"segment":"zz","segmentLen":1,"offset":0,"len":1}]}"""))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("""{"size":1,"pieces":[{"segment":"$hash","segmentLen":1,"offset":1,"len":1}]}"""))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("""{"size":1,"pieces":[{"segment":"$hash","segmentLen":1,"offset":0,"len":-1}]}"""))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("""{"size":1,"pieces":[{"segment":"$hash","segmentLen":${17L * 1024 * 1024},"offset":0,"len":1}]}"""))
        assertEquals(StreamErrorCode.BAD_ANSWER, refused("""{"size":0,"pieces":[{"segment":"$hash","segmentLen":4,"offset":0,"len":0}]}"""))
        try {
            StreamReader().push(byteArrayOf(0x7f, 0, 0, 0))
            fail("expected an over-long record to be refused")
        } catch (e: StreamError) {
            assertEquals(StreamErrorCode.BAD_ANSWER, e.code)
        }
    }

    @Test
    fun `viewStream yields and returns every shared vector, or rejects it`() =
        runBlocking {
            for (v in vectors) {
                val client = Cluster({ _, _ -> streamed(v.wire) }).client()
                val stream = client.viewStream("app", "read")
                val got = ArrayList<ByteArray>()
                try {
                    stream.chunks.collect { got += it }
                    assertTrue("${v.name} was taken", v.ok)
                    assertArrayEquals(v.name, v.bytes, got.fold(ByteArray(0)) { a, b -> a + b })
                    assertEquals(v.name, StreamedView(v.bytes!!.size.toLong(), v.sha256!!), stream.result)
                } catch (e: StreamError) {
                    assertFalse("${v.name} was refused: ${e.message}", v.ok)
                    assertNull(stream.result)
                }
            }
        }

    @Test
    fun `viewStream emits a verified prefix before a later failure`() =
        runBlocking {
            val cluster = Cluster({ _, _ -> streamed(vectors.first { it.name == "bad_trailer" }.wire) })
            val got = ArrayList<ByteArray>()
            try {
                cluster
                    .client()
                    .viewStream("app", "read")
                    .chunks
                    .collect { got += it }
                fail("expected the trailer to be refused")
            } catch (_: StreamError) {
            }
            assertTrue(got.isNotEmpty())
            assertEquals(1, cluster.nodes[0].requests.size)
        }

    @Test
    fun `viewStream posts the method and args, and a minIndex as a stale read`() =
        runBlocking {
            val cluster = Cluster({ _, _ -> streamed(vectors.first { it.name == "valid" }.wire) })
            val client = cluster.client()
            val args = buildJsonObject { put("k", 1) }
            client.viewStream("app 1", "read", args).chunks.toList()
            client.viewStream("app 1", "read", args, minIndex = 7).chunks.toList()
            val (head, _) = cluster.nodes[0].requests[0]
            assertEquals("/apps/app%201/views", head.getValue("path").jsonPrimitive.content)
            assertEquals("""{"method":"read","args":{"k":1}}""", cluster.nodes[0].requests[0].second)
            assertEquals("""{"method":"read","args":{"k":1},"minIndex":7,"consistency":"stale"}""", cluster.nodes[0].requests[1].second)
        }

    @Test
    fun `viewStream rejects a view that answered a value`() =
        runBlocking {
            val client = Cluster({ _, _ -> json(200, """{"index":1,"result":"v"}""") }).client()
            try {
                client.viewStream("app", "read").chunks.toList()
                fail("expected a StreamError")
            } catch (e: StreamError) {
                assertEquals(StreamErrorCode.BAD_ANSWER, e.code)
            }
        }

    @Test
    fun `viewStream throws the node's refusal as a typed error`() =
        runBlocking {
            val cluster = Cluster({ _, _ -> refused(403, "FORBIDDEN") })
            try {
                cluster
                    .client()
                    .viewStream("app", "read")
                    .chunks
                    .toList()
                fail("expected a CalimeroError")
            } catch (e: CalimeroError) {
                assertEquals("FORBIDDEN", e.code)
            }
            assertEquals(1, cluster.nodes[0].requests.size)
        }

    @Test
    fun `viewStream sends a 503 again, then a 429 that says when to come back`() =
        runBlocking {
            val tries = AtomicInteger()
            val wire = vectors.first { it.name == "valid" }.wire
            val cluster =
                Cluster({ _, _ ->
                    when (tries.incrementAndGet()) {
                        1 -> refused(503, "BUSY")
                        2 -> refused(429, "TOO_MANY_EXPORTS", "retry-after" to "0")
                        else -> streamed(wire)
                    }
                })
            val stream = cluster.client().viewStream("app", "read")
            stream.chunks.toList()
            assertEquals(3, cluster.nodes[0].requests.size)
            assertEquals(14L, stream.result?.size)
        }

    @Test
    fun `viewStream throws a 429 whose Retry-After is missing, not an integer or over 30 at once`() =
        runBlocking {
            for (after in listOf(null, "soon", "1.5", "-1", "31")) {
                val headers = after?.let { arrayOf("retry-after" to it) } ?: emptyArray()
                val cluster = Cluster({ _, _ -> refused(429, "TOO_MANY_EXPORTS", *headers) })
                try {
                    cluster
                        .client()
                        .viewStream("app", "read")
                        .chunks
                        .toList()
                    fail("expected a CalimeroError for $after")
                } catch (e: CalimeroError) {
                    assertEquals(429, e.status)
                    assertEquals("$after", after == "31", e is RateLimited)
                }
                assertEquals("$after", 1, cluster.nodes[0].requests.size)
            }
        }

    @Test
    fun `viewStream sends a 429 again at most four times in all`() =
        runBlocking {
            val cluster = Cluster({ _, _ -> refused(429, "TOO_MANY_EXPORTS", "retry-after" to "0") })
            try {
                cluster
                    .client()
                    .viewStream("app", "read")
                    .chunks
                    .toList()
                fail("expected RateLimited")
            } catch (_: RateLimited) {
            }
            assertEquals(4, cluster.nodes[0].requests.size)
        }

    @Test
    fun `viewStream rejects a stream sent under another content type`() =
        runBlocking {
            val wire = vectors.first { it.name == "valid" }.wire
            val client = Cluster({ _, _ -> Answer(200, listOf("content-type" to "application/octet-stream"), emptyList(), bytes = listOf(wire)) }).client()
            try {
                client.viewStream("app", "read").chunks.toList()
                fail("expected a StreamError")
            } catch (e: StreamError) {
                assertEquals(StreamErrorCode.BAD_ANSWER, e.code)
            }
        }

    @Test
    fun `callWithBody posts the bytes with the args and a minted key in headers`() =
        runBlocking {
            val cluster = Cluster({ _, _ -> json(200, RESULT) })
            val client = cluster.client()
            val data = byteArrayOf(0, -1, -128, 0x61)
            val result = client.callWithBody("app 1", "put", buildJsonObject { put("name", "a b") }, data)
            assertEquals(3, result.index)
            val (head, _) = cluster.nodes[0].requests[0]
            assertEquals("POST /apps/app%201/methods/put", "${head.getValue("method").jsonPrimitive.content} ${head.getValue("path").jsonPrimitive.content}")
            assertEquals("application/octet-stream", header(head, "content-type"))
            assertArrayEquals(data, cluster.nodes[0].bodies[0])
            val args = header(head, "x-calimero-args")!!
            assertFalse(args.contains('='))
            assertEquals(
                """{"name":"a b"}""",
                java.util.Base64
                    .getUrlDecoder()
                    .decode(args)
                    .decodeToString(),
            )
            assertTrue(header(head, "idempotency-key")!!.startsWith("node:c-"))
            client.callWithBody("app", "put", data = data, idempotencyKey = "mine")
            assertEquals("mine", header(cluster.nodes[0].requests[1].first, "idempotency-key"))
        }

    @Test
    fun `callWithBody sends a 503 again with the same key and bytes, then gives up as UnavailableError`() =
        runBlocking {
            val tries = AtomicInteger()
            val cluster = Cluster({ _, _ -> if (tries.incrementAndGet() < 3) refused(503, "BYTES_UNAVAILABLE", "retry-after" to "0") else json(200, RESULT) })
            cluster.client().callWithBody("app", "put", data = byteArrayOf(1, 2))
            val heads = cluster.nodes[0].requests.map { it.first }
            assertEquals(3, heads.size)
            assertEquals(1, heads.map { header(it, "idempotency-key") }.toSet().size)
            assertEquals(
                1,
                cluster.nodes[0]
                    .bodies
                    .map { it.toList() }
                    .toSet()
                    .size,
            )

            val down = Cluster({ _, _ -> refused(503, "BYTES_UNAVAILABLE") })
            try {
                down.client().callWithBody("app", "put", data = byteArrayOf(1))
                fail("expected UnavailableError")
            } catch (e: UnavailableError) {
                assertEquals("bytes_unavailable", e.reason)
            }
            assertEquals(7, down.nodes[0].requests.size)
        }

    @Test
    fun `callWithBody waits out a 429 that says when to come back, with the same key`() =
        runBlocking {
            val tries = AtomicInteger()
            val cluster = Cluster({ _, _ -> if (tries.incrementAndGet() < 3) refused(429, "TOO_MANY_UNUSED_BODIES", "retry-after" to "0") else json(200, RESULT) })
            cluster.client().callWithBody("app", "put", data = byteArrayOf(1, 2))
            val heads = cluster.nodes[0].requests.map { it.first }
            assertEquals(3, heads.size)
            assertEquals(1, heads.map { header(it, "idempotency-key") }.toSet().size)
        }

    @Test
    fun `callWithBody throws a 429 without Retry-After, a refusal and a bad id at once`() =
        runBlocking {
            val cluster = Cluster({ _, _ -> refused(429, "TOO_MANY_UNUSED_BODIES") })
            try {
                cluster.client().callWithBody("app", "put", data = byteArrayOf(1))
                fail("expected a CalimeroError")
            } catch (e: CalimeroError) {
                assertEquals(429, e.status)
                assertFalse(e is RateLimited)
            }
            assertEquals(1, cluster.nodes[0].requests.size)

            val refusing = Cluster({ _, _ -> refused(400, "NO_BODY_EXPECTED") })
            try {
                refusing.client().callWithBody("app", "get", data = byteArrayOf(1))
                fail("expected a CalimeroError")
            } catch (e: CalimeroError) {
                assertEquals("NO_BODY_EXPECTED", e.code)
            }
            assertEquals(1, refusing.nodes[0].requests.size)

            for (bad in listOf("", ".", "..")) {
                try {
                    refusing.client().callWithBody(bad, "put", data = byteArrayOf(1))
                    fail("expected IllegalArgumentException for '$bad'")
                } catch (_: IllegalArgumentException) {
                }
            }
            assertEquals(1, refusing.nodes[0].requests.size)
        }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test
    fun `a 429 is waited out for as long as it says, a bounded number of times, and never past the longest wait`() =
        runTest {
            var tries = 0
            val answer =
                waitOutRateLimit {
                    if (++tries < 3) throw RateLimited("SLOW", "slow", retryAfter = 3) else "done"
                }
            assertEquals("done", answer)
            assertEquals(6_000L, currentTime)

            tries = 0
            try {
                waitOutRateLimit<Unit> {
                    tries += 1
                    throw RateLimited("SLOW", "slow", retryAfter = 0)
                }
                fail("expected RateLimited")
            } catch (_: RateLimited) {
            }
            assertEquals(4, tries)

            tries = 0
            try {
                waitOutRateLimit<Unit> {
                    tries += 1
                    throw RateLimited("SLOW", "slow", retryAfter = 31)
                }
                fail("expected RateLimited")
            } catch (_: RateLimited) {
            }
            assertEquals(1, tries)
        }

    private companion object {
        const val RESULT = """{"index":3,"result":null,"receipt":{"app":"app","index":3,"resultHash":"h","node":1,"key":"k","signature":"s"}}"""
    }
}
