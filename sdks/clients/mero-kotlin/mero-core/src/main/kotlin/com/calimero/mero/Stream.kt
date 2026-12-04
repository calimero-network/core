package com.calimero.mero

import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.sha256
import com.calimero.mero.http.MeroException
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.longOrNull
import okio.Buffer
import java.security.MessageDigest

/** The content type of a view answered as a stream. */
internal const val STREAM_CONTENT_TYPE = "application/vnd.calimero.stream"
private const val SEGMENT_BYTES = 16L * 1024 * 1024 // the most a segment holds
private const val MAX_RECORD_BYTES = 64L * 1024 * 1024 // the most a client buffers of a stream's record
private const val HASH_BYTES = 32 // the trailer: SHA-256 of the bytes sent

/** What a streamed view delivered, as proven by its record and trailer. */
data class StreamedView(
    val size: Long,
    /** SHA-256 of the bytes streamed, hex. */
    val sha256: String,
)

/** A view read as a stream: [chunks] yields each part as it checks out, then [result] says what arrived. */
class ViewStream internal constructor(
    read: suspend (emit: suspend (ByteArray) -> Unit) -> StreamedView,
) {
    /** Set once [chunks] ended whole; null before, and after a collection that failed. */
    @Volatile var result: StreamedView? = null
        private set

    /**
     * The view's bytes, each part once it checks out: a whole segment against its stored hash, ranged
     * bytes only by the closing hash. Chunks seen before a [StreamError] may be a prefix: discard them.
     * Each collection reads the view again.
     */
    val chunks: Flow<ByteArray> =
        flow {
            result = null
            result = read { emit(it) }
        }
}

/** Why a stream was refused locally; a node's own refusal stays a [CalimeroError]. */
enum class StreamErrorCode { BAD_ANSWER, TAMPERED }

/** A streamed answer that failed a check here; messages carry no content. */
class StreamError(
    val code: StreamErrorCode,
    message: String,
) : MeroException(message)

private class Piece(
    val segment: String,
    val segmentLen: Long,
    val offset: Long,
    val len: Long,
)

private fun tampered(message: String) = StreamError(StreamErrorCode.TAMPERED, message)

private fun bad(message: String) = StreamError(StreamErrorCode.BAD_ANSWER, message)

private fun JsonElement?.whole(): Long? = (this as? JsonPrimitive)?.takeIf { !it.isString }?.longOrNull?.takeIf { it >= 0 }

private fun isHash(value: String?) = value != null && value.length == HASH_BYTES * 2 && value.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }

private fun fits(
    segmentLen: Long,
    offset: Long,
    len: Long,
) = segmentLen <= SEGMENT_BYTES && offset <= segmentLen && len <= segmentLen - offset && (len > 0 || segmentLen == 0L)

private fun pieceOf(p: JsonElement): Piece? {
    val o = p as? JsonObject
    val segment = (o?.get("segment") as? JsonPrimitive)?.takeIf { it.isString && isHash(it.content) }?.content
    val numbers = listOf("segmentLen", "offset", "len").map { o?.get(it).whole() }.filterNotNull().takeIf { it.size == 3 }
    val (segmentLen, offset, len) = numbers ?: return null
    return if (segment != null && fits(segmentLen, offset, len)) Piece(segment.lowercase(), segmentLen, offset, len) else null
}

/** The pieces of a stream's record, checked for shape and for adding up to its size. */
private fun pieces(record: JsonElement): List<Piece> {
    val obj = record as? JsonObject
    val size = obj?.get("size").whole()
    val parsed = (obj?.get("pieces") as? JsonArray)?.takeIf { it.isNotEmpty() }?.map(::pieceOf)
    if (size == null || parsed == null || parsed.any { it == null }) throw bad("the stream's record is not valid")
    val out = parsed.filterNotNull()
    if (out.sumOf { it.len } != size) throw bad("the stream's record does not add up to its size")
    return out
}

/**
 * Takes a streamed answer chunk by chunk and gives back the authentic plaintext each completes:
 * a record naming the pieces, their bytes, then the SHA-256 of those bytes, as core's `StreamReader`
 * reads it. Any [StreamError] means the answer is not to be trusted. Memory stays at one segment.
 */
internal class StreamReader {
    private val held = Buffer()
    private var record: List<Piece>? = null
    private var piece = 0
    private val hash = MessageDigest.getInstance("SHA-256")
    private var done: String? = null
    private var total = 0L

    /** The plaintext [chunk] completes, in order; throws once the answer fails a check. */
    fun push(chunk: ByteArray): List<ByteArray> {
        if (done != null && chunk.isNotEmpty()) throw tampered("the stream went on past its trailer")
        held.write(chunk)
        val out = ArrayList<ByteArray>()
        var more = true
        while (more) more = if (record == null) readRecord() else readPiece(out)
        return out
    }

    /** The stream's total length and SHA-256 once it ended whole; throws for one cut short. */
    fun finish(): StreamedView = StreamedView(total, done ?: throw tampered("the stream ended before its trailer"))

    private fun readRecord(): Boolean {
        if (held.size < 4) return false
        val len = held.peek().readInt().toLong() and 0xffffffffL
        if (len > MAX_RECORD_BYTES) throw bad("the stream's record is too long")
        if (held.size < 4 + len) return false
        held.skip(4)
        val parsed =
            try {
                Json.parseToJsonElement(held.readUtf8(len))
            } catch (_: IllegalArgumentException) {
                throw bad("the stream's record is not JSON")
            }
        record = pieces(parsed).also { list -> total = list.sumOf { it.len } }
        return true
    }

    private fun readPiece(out: MutableList<ByteArray>): Boolean {
        val current = record?.getOrNull(piece) ?: return readTrailer()
        if (held.size < current.len) return false
        val bytes = held.readByteArray(current.len)
        if (current.offset == 0L && current.len == current.segmentLen && Hex.encode(sha256(bytes)) != current.segment) {
            throw tampered("segment $piece is not the one the stream lists")
        }
        hash.update(bytes)
        piece += 1
        if (bytes.isNotEmpty()) out += bytes
        return true
    }

    private fun readTrailer(): Boolean {
        if (held.size < HASH_BYTES) return false
        val trailer = Hex.encode(held.readByteArray(HASH_BYTES.toLong()))
        if (Hex.encode(hash.digest()) != trailer) throw tampered("the stream is not what its trailer hashes")
        done = trailer
        if (held.size > 0) throw tampered("the stream went on past its trailer")
        return false
    }
}
