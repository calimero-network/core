import CryptoKit
import Foundation

// Checking a file's segments, byte for byte as core's `calimero-sealed` crate
// (`file.rs`) names them: a file is its content cut into 16 MiB segments, each
// named by its SHA-256, and the file by the hash of that list. A file is not
// encrypted on its own: it moves only over the sealed channel
// (https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps).
// Port of mero-js `sealed/file.ts`.

/// Why an export was refused here. A node's own refusal stays the client's
/// typed error (``CalimeroError``). Messages carry no file content.
/// (== mero-js `ExportError`.)
public struct ExportError: Error, LocalizedError, Sendable, Equatable {
    /// What failed. (== mero-js `ExportErrorCode`.)
    public enum Code: String, Sendable {
        /// The node's answer is malformed.
        case badAnswer = "BAD_ANSWER"
        /// The segments the node listed are not the file asked for.
        case notTheFile = "NOT_THE_FILE"
        /// A segment, or the whole file's size or hash, did not check out.
        case tampered = "TAMPERED"
        /// A segment is longer than a whole segment.
        case tooLarge = "TOO_LARGE"
        /// The task was cancelled.
        case aborted = "ABORTED"
    }

    public let code: Code
    public let message: String

    public init(_ code: Code, _ message: String) {
        self.code = code
        self.message = message
    }

    public var errorDescription: String? { "\(code.rawValue): \(message)" }
}

/// The segment format's size and the file id over it. (== mero-js `sealed/file.ts`.)
public enum SealedFile {
    /// Bytes of every segment of a file but the last (16 MiB); the last holds
    /// 1 to that many, or 0 for an empty file. (== mero-js `SEGMENT_BYTES`.)
    public static let segmentBytes = 16 * 1024 * 1024
    static let segmentDomain = Data("calimero.file.segments.v2\0".utf8)

    /// The file id: SHA-256 over the domain, the segment count (u32
    /// big-endian) and the ordered segment hashes. (== mero-js `fileId`.)
    public static func fileId(_ segments: [Data]) -> Data {
        var hasher = SHA256()
        hasher.update(data: segmentDomain)
        hasher.update(data: BigEndian.u32(UInt32(segments.count)))
        for segment in segments { hasher.update(data: segment) }
        return Data(hasher.finalize())
    }
}

/// Joins a file's segments in order, each checked against the file's list
/// (and its length) before any of it is handed on, then the whole against the
/// content's size and SHA-256. What it answers is authentic but may be a
/// prefix of the file until ``finish(expectingSize:sha256:)`` returns.
/// (== mero-js `SegmentReader`.)
public struct SegmentReader: Sendable {
    private let segments: [String]
    private var next = 0
    private var size = 0
    private var hash = SHA256()

    /// A reader for the file whose ordered segment hashes are `segments`.
    public init(segments: [Data]) {
        self.segments = segments.map { Hex.encode($0) }
    }

    /// Take the next segment; answers its bytes once they check out.
    public mutating func push(_ segment: Data) throws -> Data {
        guard next < segments.count else { throw ExportError(.tampered, "the file has no segment \(next)") }
        let last = next + 1 == segments.count
        let fits =
            last
            ? segment.count <= SealedFile.segmentBytes && (!segment.isEmpty || next == 0)
            : segment.count == SealedFile.segmentBytes
        guard fits else { throw ExportError(.tampered, "segment \(next) is not the length a segment there has") }
        guard Hex.encode(SHA256.hash(data: segment)) == segments[next] else {
            throw ExportError(.tampered, "segment \(next) is not the one the file lists")
        }
        next += 1
        hash.update(data: segment)
        size += segment.count
        return segment
    }

    /// Check the whole content's size and SHA-256 (hex); refuses a missing segment.
    public mutating func finish(expectingSize size: Int, sha256: String) throws {
        guard next == segments.count else { throw ExportError(.tampered, "the file is missing segments") }
        guard self.size == size, Hex.encode(hash.finalize()) == sha256 else {
            throw ExportError(.tampered, "the file is not the size and hash it was recorded with")
        }
    }
}
