import CryptoKit
import Foundation

// A view answered as a stream of byte parts, as core's `StreamReader` reads it:
// a record naming the pieces, their bytes, then the SHA-256 of those bytes. A
// whole-segment piece is checked against its listed hash, a ranged one only by
// the trailer. (== mero-js `sealed/stream.ts`.)

/// The content type of a view answered as a stream.
public let streamContentType = "application/vnd.calimero.stream"

private let segmentBytes = 16 * 1024 * 1024  // the most a segment holds
private let maxRecordBytes = 64 * 1024 * 1024  // the most a client buffers of a stream's record
private let hashBytes = 32  // the trailer: SHA-256 of the bytes sent

/// A streamed answer that failed a check here; messages carry no content. A
/// node's own refusal stays a ``CalimeroError``.
public enum StreamError: Error, Equatable, Sendable {
    /// The answer is not a stream, or its record is not a valid one.
    case badAnswer(String)
    /// The bytes are not what the record and trailer vouch for, or the stream was cut short or went on.
    case tampered(String)
}

extension StreamError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .badAnswer(let m), .tampered(let m): return m
        }
    }
}

/// What a stream delivered, as proven by its record and trailer.
public struct StreamSummary: Sendable, Equatable {
    public let size: Int
    /// SHA-256 of the bytes streamed, hex.
    public let sha256: String
}

private struct Piece: Decodable {
    let segment: String
    let segmentLen: Int
    let offset: Int
    let len: Int
}

private struct Record: Decodable {
    let size: Int
    let pieces: [Piece]
}

/// Takes a streamed answer chunk by chunk and gives back the authentic
/// plaintext each completes. Any ``StreamError`` means the answer is not to be
/// trusted. Memory stays at one segment.
struct StreamReader {
    private var buffer = Data()
    private var record: [(hash: Data, piece: Piece)]?
    private var next = 0
    private var hash = SHA256()
    private var trailer: String?
    private var total = 0

    /// The plaintext `chunk` completes, in order; throws once the answer fails a check.
    mutating func push(_ chunk: Data) throws -> [Data] {
        if trailer != nil, !chunk.isEmpty { throw StreamError.tampered("the stream went on past its trailer") }
        buffer.append(chunk)
        var out: [Data] = []
        while try record == nil ? readRecord() : readPiece(&out) {}
        return out
    }

    /// The stream's size and SHA-256 once it ended whole; throws for one cut short.
    func finish() throws -> StreamSummary {
        guard let trailer else { throw StreamError.tampered("the stream ended before its trailer") }
        return StreamSummary(size: total, sha256: trailer)
    }

    private mutating func take(_ count: Int) -> Data {
        let bytes = Data(buffer.prefix(count))
        buffer = Data(buffer.dropFirst(count))
        return bytes
    }

    private mutating func readRecord() throws -> Bool {
        guard buffer.count >= 4 else { return false }
        let head = buffer.prefix(4)
        let length = head.reduce(0) { $0 << 8 | Int($1) }
        if length > maxRecordBytes { throw StreamError.badAnswer("the stream's record is too long") }
        guard buffer.count >= 4 + length else { return false }
        let json = take(4 + length).dropFirst(4)
        let parsed: Record
        do {
            parsed = try JSONDecoder().decode(Record.self, from: json)
        } catch {
            throw StreamError.badAnswer("the stream's record is not one")
        }
        record = try Self.pieces(parsed)
        total = parsed.size
        return true
    }

    private static func pieces(_ record: Record) throws -> [(hash: Data, piece: Piece)] {
        let bad = StreamError.badAnswer("the stream's record names a bad piece")
        guard record.size >= 0, !record.pieces.isEmpty else {
            throw StreamError.badAnswer("the stream's record is not one")
        }
        var sum = 0
        let out = try record.pieces.map { piece -> (hash: Data, piece: Piece) in
            guard piece.segmentLen >= 0, piece.offset >= 0, piece.len >= 0, piece.segmentLen <= segmentBytes,
                piece.offset <= piece.segmentLen, piece.len <= piece.segmentLen - piece.offset,
                piece.len > 0 || piece.segmentLen == 0,
                let hash = try? Hex.decode(piece.segment, label: "segment hash", bytes: hashBytes)
            else { throw bad }
            sum += piece.len
            return (hash, piece)
        }
        if sum != record.size { throw StreamError.badAnswer("the stream's record does not add up to its size") }
        return out
    }

    private mutating func readPiece(_ out: inout [Data]) throws -> Bool {
        guard let record, next < record.count else { return try readTrailer() }
        let (listed, piece) = record[next]
        guard buffer.count >= piece.len else { return false }
        let bytes = take(piece.len)
        if piece.offset == 0, piece.len == piece.segmentLen, Data(SHA256.hash(data: bytes)) != listed {
            throw StreamError.tampered("segment \(next) is not the one the stream lists")
        }
        hash.update(data: bytes)
        next += 1
        if !bytes.isEmpty { out.append(bytes) }
        return true
    }

    private mutating func readTrailer() throws -> Bool {
        guard buffer.count >= hashBytes else { return false }
        let sent = take(hashBytes)
        let computed = hash
        guard Data(computed.finalize()) == sent else {
            throw StreamError.tampered("the stream is not what its trailer hashes")
        }
        trailer = Hex.encode(sent)
        if !buffer.isEmpty { throw StreamError.tampered("the stream went on past its trailer") }
        return false
    }
}
