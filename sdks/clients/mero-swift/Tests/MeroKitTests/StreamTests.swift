import Foundation
import XCTest

@testable import MeroKit

/// A stream read as core's `StreamReader` reads it, over core's own vectors
/// (`Fixtures/streams/stream-vectors.json`, a copy of core's
/// `crates/client/tests/fixtures/stream-vectors.json` that
/// `scripts/refresh-vectors.sh` makes). Port of mero-js `view-stream.test.ts`.
final class StreamTests: XCTestCase {
    private struct Vector: Decodable {
        let name: String
        let wire: String
        let ok: Bool
        let bytes: String?
        let sha256: String?
    }

    private struct Vectors: Decodable {
        let vectors: [Vector]
    }

    private func vectors() throws -> [Vector] {
        try JSONDecoder().decode(Vectors.self, from: try fixture("streams/stream-vectors.json")).vectors
    }

    /// Everything `wire` yields in chunks of `size` (all of it at once for 0), then its summary.
    private func read(_ wire: Data, chunk size: Int) throws -> (bytes: Data, summary: StreamSummary) {
        var reader = StreamReader()
        var out = Data()
        let step = size == 0 ? max(wire.count, 1) : size
        var at = 0
        repeat {
            let end = min(at + step, wire.count)
            for part in try reader.push(wire.subdata(in: at..<end)) { out.append(part) }
            at = end
        } while at < wire.count
        return (out, try reader.finish())
    }

    func testEveryVectorAtEveryChunkSize() throws {
        let all = try vectors()
        XCTAssertEqual(all.count, 10)
        for vector in all {
            let wire = hexBytes(vector.wire)
            for size in [1, 7, 0] {
                let label = "\(vector.name) in chunks of \(size)"
                if vector.ok {
                    let (bytes, summary) = try read(wire, chunk: size)
                    XCTAssertEqual(bytes, hexBytes(try XCTUnwrap(vector.bytes)), label)
                    XCTAssertEqual(summary.size, bytes.count, label)
                    XCTAssertEqual(summary.sha256, vector.sha256, label)
                } else {
                    XCTAssertThrowsError(try read(wire, chunk: size), label) { error in
                        XCTAssertTrue(error is StreamError, "\(label): \(error)")
                    }
                }
            }
        }
    }

    func testYieldsAPieceAsSoonAsItVerifies() throws {
        let valid = try XCTUnwrap(vectors().first { $0.name == "valid" })
        let wire = hexBytes(valid.wire)
        var reader = StreamReader()
        let record = 4 + wire.prefix(4).reduce(0) { $0 << 8 | Int($1) }
        XCTAssertTrue(try reader.push(wire.prefix(record)).isEmpty)
        let first = try reader.push(wire.subdata(in: record..<(record + 6)))
        XCTAssertEqual(first, [Data("hello ".utf8)], "the first piece is out before the rest has arrived")
    }

    func testRefusesAnAnswerThatEndsBeforeItsTrailer() throws {
        let valid = try XCTUnwrap(vectors().first { $0.name == "valid" })
        var reader = StreamReader()
        _ = try reader.push(hexBytes(valid.wire).dropLast(1))
        XCTAssertThrowsError(try reader.finish()) {
            XCTAssertEqual($0 as? StreamError, .tampered("the stream ended before its trailer"))
        }
    }

    func testRefusesBytesAfterTheTrailerInALaterChunk() throws {
        let valid = try XCTUnwrap(vectors().first { $0.name == "valid" })
        var reader = StreamReader()
        _ = try reader.push(hexBytes(valid.wire))
        XCTAssertThrowsError(try reader.push(Data([0]))) {
            XCTAssertEqual($0 as? StreamError, .tampered("the stream went on past its trailer"))
        }
    }

    func testRefusesARecordThatIsNotOne() {
        var reader = StreamReader()
        let notJSON = Data("nope".utf8)
        XCTAssertThrowsError(try reader.push(Data([0, 0, 0, UInt8(notJSON.count)]) + notJSON)) {
            XCTAssertEqual($0 as? StreamError, .badAnswer("the stream's record is not one"))
        }
    }
}
