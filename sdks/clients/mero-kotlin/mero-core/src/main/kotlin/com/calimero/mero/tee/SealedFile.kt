package com.calimero.mero.tee

import com.calimero.mero.ExportError
import com.calimero.mero.ExportErrorCode
import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.concat
import com.calimero.mero.crypto.sha256
import java.security.MessageDigest

/*
 * Checking a file's segments, byte for byte as core's `calimero-sealed` crate (`file.rs`) names
 * them (mero-js `sealed/file.ts`): a file is its content cut into 16 MiB segments, each named by its
 * SHA-256, and the file by the hash of that list. A file is not encrypted on its own: it moves only
 * over the sealed channel
 * (https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps).
 */

/** Bytes of every segment of a file but the last (16 MiB); the last holds 1 to that many, or 0 for an empty file. */
internal const val SEGMENT_BYTES: Int = 16 * 1024 * 1024

private val SEGMENT_DOMAIN = "calimero.file.segments.v2\u0000".encodeToByteArray() // prefix of a file id's preimage

private fun u32be(value: Int): ByteArray = ByteArray(4) { i -> (value ushr (8 * (3 - i))).toByte() }

private fun tampered(message: String): Nothing = throw ExportError(ExportErrorCode.TAMPERED, message)

/** The file id: SHA-256 over the domain, the segment count (u32 big-endian) and the ordered segment hashes. */
@Suppress("SpreadOperator")
internal fun fileId(segments: List<ByteArray>): ByteArray = sha256(concat(SEGMENT_DOMAIN, u32be(segments.size), *segments.toTypedArray()))

/**
 * Joins a file's segments in order, each checked against the list (and its length) before any of it
 * is handed on, then the whole against the content's size and SHA-256. Output is authentic but may
 * be a prefix of the file until [finishExpecting] returns.
 */
internal class SegmentReader(
    segments: List<ByteArray>,
) {
    private val segments: List<String> = segments.map(Hex::encode)
    private var next = 0
    private var size = 0L
    private val hash = MessageDigest.getInstance("SHA-256")

    /** Take the next segment; returns its bytes once they check out. */
    fun push(segment: ByteArray): ByteArray {
        val want = segments.getOrNull(next) ?: tampered("the file has no segment $next")
        val last = next + 1 == segments.size
        val fits =
            if (last) segment.size <= SEGMENT_BYTES && (segment.isNotEmpty() || next == 0) else segment.size == SEGMENT_BYTES
        if (!fits) tampered("segment $next is not the length a segment there has")
        if (Hex.encode(sha256(segment)) != want) tampered("segment $next is not the one the file lists")
        next += 1
        hash.update(segment)
        size += segment.size
        return segment
    }

    /** Check the whole content's size and SHA-256; refuses a missing segment. */
    fun finishExpecting(
        size: Long,
        sha256Hex: String,
    ) {
        if (next != segments.size) tampered("the file is missing segments")
        if (this.size != size || Hex.encode(hash.digest()) != sha256Hex) {
            tampered("the file is not the size and hash it was recorded with")
        }
    }
}
