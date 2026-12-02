package com.calimero.mero

import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.sha256
import com.calimero.mero.tee.SEGMENT_BYTES
import com.calimero.mero.tee.SealedFileTest
import com.calimero.mero.tee.fileId
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.asResponseBody
import okio.Buffer
import okio.Source
import okio.Timeout
import okio.buffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream

/** mero-js `client/export-file.test.ts`: [exportFileTo] against a node holding one file. */
class ExportFileTest {
    private companion object {
        val small by lazy { SealedFileTest.file(70_000) }
        val empty by lazy { SealedFileTest.file(0) }
        val big by lazy { SealedFileTest.file(SEGMENT_BYTES + 5) }
    }

    private fun response(
        body: Source,
        headers: Map<String, String> = emptyMap(),
    ): Response =
        Response
            .Builder()
            .request(Request.Builder().url("http://node.test/").build())
            .protocol(Protocol.HTTP_1_1)
            .code(200)
            .message("")
            .apply { headers.forEach { (k, v) -> header(k, v) } }
            .body(body.buffer().asResponseBody(null, headers["content-length"]?.toLong() ?: -1))
            .build()

    private fun bytes(data: ByteArray): Source = Buffer().write(data)

    /** A node holding [f]: its export answer (changeable with [change]) and its segments (each replaceable with [segmentOf]). */
    private inner class Node(
        val f: SealedFileTest.TestFile,
        change: (MutableMap<String, JsonElement>) -> Unit = {},
        val segmentOf: (Int) -> ByteArray = { f.segments[it] },
        var respond: ((Int) -> Response)? = null,
    ) : ExportTransport {
        val calls = mutableListOf<String>()
        var answer: JsonElement =
            mutableMapOf<String, JsonElement>(
                "app" to JsonPrimitive(f.app),
                "id" to JsonPrimitive(f.id),
                "size" to JsonPrimitive(f.size),
                "sha256" to JsonPrimitive(f.sha256),
                "segments" to JsonArray(f.hashes.map(::JsonPrimitive)),
            ).also(change).let(::JsonObject)
        var exportOverride: (suspend () -> JsonElement)? = null

        override suspend fun export(
            app: String,
            id: String,
        ): JsonElement {
            calls += "POST apps/$app/files/$id/export"
            return exportOverride?.invoke() ?: answer
        }

        override suspend fun segment(
            app: String,
            id: String,
            k: Int,
        ): Response {
            calls += "GET apps/$app/files/$id/segments/$k"
            return respond?.invoke(k) ?: response(bytes(segmentOf(k)))
        }
    }

    private class Sink : FileSink {
        val chunks = mutableListOf<ByteArray>()

        override suspend fun write(chunk: ByteArray) {
            chunks += chunk
        }

        fun joined(): ByteArray = ByteArrayOutputStream().apply { chunks.forEach(::write) }.toByteArray()
    }

    private fun run(
        n: Node,
        f: SealedFileTest.TestFile = n.f,
        out: Sink = Sink(),
        id: String = f.id,
    ) = runBlocking { exportFileTo(n, f.app, id, out) }

    private fun codeOf(block: () -> Unit): String =
        try {
            block()
            "resolved"
        } catch (e: ExportError) {
            e.code.name
        } catch (e: Exception) {
            "not an ExportError: $e"
        }

    private fun messageOf(block: () -> Unit): String =
        try {
            block()
            "resolved"
        } catch (e: Exception) {
            e.message.orEmpty()
        }

    private fun assertRefused(
        message: String,
        block: () -> Unit,
    ) {
        val got = messageOf(block)
        assertTrue("'$got' does not contain '$message'", got.contains(message))
    }

    private fun flipped(data: ByteArray) = data.copyOf().also { it[3] = (it[3].toInt() xor 1).toByte() }

    @Test
    fun `writes a one-segment file and proves it`() {
        val n = Node(small)
        val out = Sink()
        assertEquals(ExportedFile(small.size, small.sha256), run(n, out = out))
        assertArrayEquals(small.content, out.joined())
        assertEquals(listOf("POST apps/app-1/files/${small.id}/export", "GET apps/app-1/files/${small.id}/segments/0"), n.calls)
    }

    @Test
    fun `writes a file of several segments, one segment at a time`() {
        val out = Sink()
        run(Node(big), out = out)
        assertEquals(listOf(SEGMENT_BYTES, 5), out.chunks.map { it.size })
        assertEquals(big.sha256, Hex.encode(sha256(out.joined())))
    }

    @Test
    fun `writes nothing for an empty file`() {
        val out = Sink()
        assertEquals(ExportedFile(0, empty.sha256), run(Node(empty), out = out))
        assertTrue(out.chunks.isEmpty())
    }

    @Test
    fun `exportFile returns the bytes`() {
        assertArrayEquals(small.content, runBlocking { exportFile(Node(small), small.app, small.id) })
    }

    @Test
    fun `refuses a segment with wrong bytes before any of them reach the sink`() {
        val out = Sink()
        val n = Node(small, segmentOf = { flipped(small.segments[it]) })
        assertEquals("TAMPERED", codeOf { run(n, out = out) })
        assertRefused("is not the one the file lists") { run(n) }
        assertTrue(out.chunks.isEmpty())
    }

    @Test
    fun `refuses a short segment before the last`() {
        val out = Sink()
        val n = Node(big, segmentOf = { if (it == 0) big.segments[0].copyOf(10) else big.segments[it] })
        assertEquals("TAMPERED", codeOf { run(n, out = out) })
        assertTrue(out.chunks.isEmpty())
    }

    @Test
    fun `refuses a segment list that does not hash to the id, before fetching a segment`() {
        val n = Node(small, { it["segments"] = JsonArray(listOf(JsonPrimitive("07".repeat(32)))) })
        assertEquals("NOT_THE_FILE", codeOf { run(n) })
        assertEquals(1, n.calls.size)
    }

    @Test
    fun `writes a file asked for by the old id it had before rc 41, which the node names as aliasOf`() {
        val old = "09".repeat(32)
        val out = Sink()
        run(Node(small, { it["aliasOf"] = JsonPrimitive(old) }), out = out, id = old)
        assertArrayEquals(small.content, out.joined())
    }

    @Test
    fun `refuses an aliasOf that is not the id asked for`() {
        val n = Node(small, { it["aliasOf"] = JsonPrimitive("08".repeat(32)) })
        assertEquals("NOT_THE_FILE", codeOf { run(n, id = "09".repeat(32)) })
    }

    @Test
    fun `refuses a consistent answer for a file other than the one asked for`() {
        assertRefused("are not the file") { run(Node(empty), id = small.id) }
    }

    @Test
    fun `refuses an empty segment list even when it hashes to the requested id`() {
        val id = Hex.encode(fileId(emptyList()))
        val n =
            Node(small, {
                it["segments"] = JsonArray(emptyList())
                it["id"] = JsonPrimitive(id)
            })
        assertRefused("are not the file") { run(n, id = id) }
    }

    @Test
    fun `refuses a wrong total SHA-256`() {
        assertEquals("TAMPERED", codeOf { run(Node(small, { it["sha256"] = JsonPrimitive("00".repeat(32)) })) })
    }

    @Test
    fun `refuses a wrong total size`() {
        assertRefused("size and hash") { run(Node(small, { it["size"] = JsonPrimitive(small.size + 1) })) }
    }

    // ---------------------------------------------------------------- bounded segment reads

    /** A body of [chunk]-sized pieces, forever, counting reads and noting a close. */
    private class Endless(
        val chunk: Int,
        val delayMs: Long = 0,
    ) : Source {
        @Volatile var reads = 0

        @Volatile var closed = false

        override fun read(
            sink: Buffer,
            byteCount: Long,
        ): Long {
            if (closed) throw java.io.IOException("closed")
            reads += 1
            if (delayMs > 0) Thread.sleep(delayMs)
            val n = minOf(byteCount, chunk.toLong())
            sink.write(ByteArray(n.toInt()))
            return n
        }

        override fun timeout(): Timeout = Timeout.NONE

        override fun close() {
            closed = true
        }
    }

    @Test
    fun `refuses a declared length past a whole segment without reading the body`() {
        val s = Endless(1024)
        val out = Sink()
        val n = Node(small, respond = { _ -> response(s, mapOf("content-length" to (SEGMENT_BYTES + 1).toString())) })
        assertEquals("TOO_LARGE", codeOf { run(n, out = out) })
        assertTrue(s.reads <= 1)
        assertTrue(s.closed)
        assertTrue(out.chunks.isEmpty())
    }

    @Test
    fun `stops reading a stream that runs past a whole segment, the last segment included`() {
        val s = Endless(1 shl 20)
        val n = Node(small, respond = { _ -> response(s) })
        assertEquals("TOO_LARGE", codeOf { run(n) })
        assertTrue("${s.reads} reads", s.reads < 3_000)
        assertTrue(s.closed)
    }

    // ---------------------------------------------------------------- cancellation

    @Test
    fun `stops a download that never ends when the coroutine is cancelled`() =
        runBlocking {
            val s = Endless(16, delayMs = 5)
            val n = Node(small, respond = { _ -> response(s) })
            val started = System.nanoTime()
            val outcome =
                try {
                    withTimeout(200) { exportFileTo(n, small.app, small.id, Sink()) }
                    "resolved"
                } catch (e: CancellationException) {
                    "cancelled"
                }
            assertEquals("cancelled", outcome)
            assertTrue((System.nanoTime() - started) / 1_000_000 < 5_000)
            delay(50)
            assertTrue(s.closed)
        }

    @Test
    fun `does not start when already cancelled`() =
        runBlocking {
            val n = Node(small)
            val job =
                async(Dispatchers.Default) {
                    kotlinx.coroutines.currentCoroutineContext().let { (it[kotlinx.coroutines.Job])!!.cancel() }
                    exportFileTo(n, small.app, small.id, Sink())
                }
            val outcome =
                try {
                    job.await()
                    "resolved"
                } catch (_: CancellationException) {
                    "cancelled"
                }
            assertEquals("cancelled", outcome)
            assertTrue(n.calls.isEmpty())
        }

    // ---------------------------------------------------------------- error codes

    @Test
    fun `turns a malformed answer into BAD_ANSWER`() {
        val bad: List<(MutableMap<String, JsonElement>) -> Unit> =
            listOf(
                { it["segments"] = JsonPrimitive("nope") },
                { it["segments"] = JsonArray(listOf(JsonPrimitive(7))) },
                { it["segments"] = JsonArray(listOf(JsonPrimitive("zz"))) },
                { it["app"] = JsonPrimitive(5) },
                { it.remove("id") },
                { it["size"] = JsonPrimitive("3") },
                { it["size"] = JsonPrimitive(1.5) },
                { it["size"] = JsonPrimitive(-1) },
                { it["size"] = JsonPrimitive(1L shl 60) },
                { it["sha256"] = JsonNull },
                { it["sha256"] = JsonPrimitive("ab") },
            )
        for (change in bad) assertEquals("BAD_ANSWER", codeOf { run(Node(small, change)) })
        val n = Node(small).also { it.exportOverride = { JsonNull } }
        assertEquals("BAD_ANSWER", codeOf { run(n) })
    }

    @Test
    fun `leaves the node's own refusal as its error`() {
        val n = Node(small).also { it.exportOverride = { throw NotFound("no such file") } }
        assertTrue(codeOf { run(n) }.startsWith("not an ExportError"))
    }
}
