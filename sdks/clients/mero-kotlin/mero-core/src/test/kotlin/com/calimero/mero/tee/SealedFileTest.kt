package com.calimero.mero.tee

import com.calimero.mero.ExportError
import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.concat
import com.calimero.mero.crypto.sha256
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/** mero-js `sealed/file.test.ts`: the file id and [SegmentReader], against core's `crates/sealed/src/file.rs`. */
class SealedFileTest {
    /** A file as a node holds it: its content cut into 16 MiB segments, and its id. */
    internal class TestFile(
        val app: String,
        val content: ByteArray,
    ) {
        val segments: List<ByteArray> =
            if (content.isEmpty()) {
                listOf(ByteArray(0))
            } else {
                (content.indices step SEGMENT_BYTES).map { content.copyOfRange(it, minOf(content.size, it + SEGMENT_BYTES)) }
            }
        val hashes: List<String> = segments.map { Hex.encode(sha256(it)) }
        val id: String = Hex.encode(fileId(segments.map(::sha256)))
        val size: Long = content.size.toLong()
        val sha256: String = Hex.encode(sha256(content))
    }

    internal companion object {
        fun plain(len: Int) = ByteArray(len) { (it % 251).toByte() }

        fun file(
            len: Int,
            app: String = "app-1",
        ) = TestFile(app, plain(len))
    }

    private inline fun refuses(
        message: String,
        block: () -> Unit,
    ) {
        try {
            block()
        } catch (e: ExportError) {
            assertTrue("'${e.message}' does not contain '$message'", e.message.orEmpty().contains(message))
            return
        }
        fail("expected a refusal containing '$message'")
    }

    private fun filled(
        len: Int,
        byte: Int,
    ) = ByteArray(len) { byte.toByte() }

    @Test
    fun `the id matches the Rust known answer`() {
        // core's crates/sealed/src/file.rs `the_id_matches_its_known_answer`: SHA-256(domain || u32 BE count || hashes)
        assertEquals(
            "8605aa3dd12dc35441095cde7cb283a339f1899894de0b0698454e0d3bdb4920",
            Hex.encode(fileId(listOf(filled(32, 1), filled(32, 2)))),
        )
    }

    @Test
    fun `the id changes with any change of the list`() {
        val (a, b, c) = listOf(filled(32, 1), filled(32, 2), filled(32, 3))
        val id = Hex.encode(fileId(listOf(a, b, c)))
        assertNotEquals(id, Hex.encode(fileId(listOf(a, b))))
        assertNotEquals(id, Hex.encode(fileId(listOf(b, a, c))))
        assertNotEquals(id, Hex.encode(fileId(listOf(a, b, c, c))))
    }

    @Test
    fun `a segment is 16 MiB`() = assertEquals(16 * 1024 * 1024, SEGMENT_BYTES)

    @Test
    fun `passes segments that check out and proves the whole`() {
        val one = filled(SEGMENT_BYTES, 7)
        val two = filled(5, 8)
        val reader = SegmentReader(listOf(sha256(one), sha256(two)))
        assertSame(one, reader.push(one))
        assertSame(two, reader.push(two))
        reader.finishExpecting(SEGMENT_BYTES + 5L, Hex.encode(sha256(concat(one, two))))
    }

    @Test
    fun `takes the one empty segment of an empty file`() {
        val reader = SegmentReader(listOf(sha256(ByteArray(0))))
        reader.push(ByteArray(0))
        reader.finishExpecting(0, Hex.encode(sha256(ByteArray(0))))
    }

    @Test
    fun `refuses a segment whose bytes are not its hash`() {
        val reader = SegmentReader(listOf(sha256(filled(5, 1))))
        refuses("is not the one the file lists") { reader.push(filled(5, 2)) }
    }

    @Test
    fun `refuses a short segment before the last, even one that matches its hash`() {
        val short = filled(10, 1)
        val reader = SegmentReader(listOf(sha256(short), sha256(short)))
        refuses("not the length") { reader.push(short) }
    }

    @Test
    fun `refuses an empty last segment after others`() {
        val full = filled(SEGMENT_BYTES, 1)
        val reader = SegmentReader(listOf(sha256(full), sha256(ByteArray(0))))
        reader.push(full)
        refuses("not the length") { reader.push(ByteArray(0)) }
    }

    @Test
    fun `refuses a segment past the list, a missing one, and a wrong size or hash`() {
        val data = filled(5, 1)
        val reader = SegmentReader(listOf(sha256(data)))
        reader.push(data)
        refuses("has no segment 1") { reader.push(data) }
        refuses("size and hash") { reader.finishExpecting(6, "00".repeat(32)) }

        refuses("missing segments") { SegmentReader(listOf(sha256(data), sha256(data))).finishExpecting(0, "00".repeat(32)) }

        val wrongHash = SegmentReader(listOf(sha256(data)))
        wrongHash.push(data)
        refuses("size and hash") { wrongHash.finishExpecting(5, "00".repeat(32)) }
    }
}
