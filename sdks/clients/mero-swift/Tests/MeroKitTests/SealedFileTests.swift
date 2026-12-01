import CryptoKit
import Foundation
import MeroKitTestSupport
import XCTest

@testable import MeroKit

func fixture(_ name: String) throws -> Data {
    guard let root = Bundle.module.resourceURL else { throw CocoaError(.fileNoSuchFile) }
    return try Data(contentsOf: root.appendingPathComponent("Fixtures/\(name)"))
}

func hexBytes(_ value: String) -> Data {
    // swiftlint:disable:next force_try
    try! Hex.decodeUnsized(value, label: "vector")
}

/// `byte i = i % 251`, the content of every test file.
func plaintext(_ length: Int) -> Data {
    let cycle = Data((0..<251).map { UInt8($0) })
    var out = Data(capacity: length + 251)
    while out.count < length { out.append(cycle) }
    return out.prefix(length)
}

/// A file as a node holds it: its content cut into 16 MiB segments, and its id.
struct TestFile {
    let app: String
    let content: Data
    let segments: [Data]
    let hashes: [String]
    let id: String
    let sha256: String

    init(_ length: Int, app: String = "app-1") {
        self.app = app
        let bytes = plaintext(length)
        let parts =
            length == 0
            ? [Data()]
            : stride(from: 0, to: length, by: SealedFile.segmentBytes).map {
                Data(bytes[$0..<min(length, $0 + SealedFile.segmentBytes)])
            }
        content = bytes
        segments = parts
        let raw = parts.map { Data(SHA256.hash(data: $0)) }
        hashes = raw.map { Hex.encode($0) }
        id = Hex.encode(SealedFile.fileId(raw))
        sha256 = Hex.encode(SHA256.hash(data: content))
    }

    var size: Int { content.count }
}

/// The file id and ``SegmentReader`` against core's `crates/sealed/src/file.rs`.
/// Port of mero-js `sealed/file.test.ts`.
final class SealedFileTests: XCTestCase {
    private func code(_ body: () throws -> Void) -> String {
        do {
            try body()
            return "passed"
        } catch let error as ExportError {
            return error.code.rawValue + ": " + error.message
        } catch {
            return "not an ExportError: \(error)"
        }
    }

    private func filled(_ count: Int, _ byte: UInt8) -> Data { Data(repeating: byte, count: count) }

    private func sha(_ data: Data) -> Data { Data(SHA256.hash(data: data)) }

    func testTheIdMatchesTheRustKnownAnswer() {
        // core's crates/sealed/src/file.rs `the_id_matches_its_known_answer`:
        // SHA-256(domain || u32 BE count || hashes) over [[1; 32], [2; 32]].
        XCTAssertEqual(
            Hex.encode(SealedFile.fileId([filled(32, 1), filled(32, 2)])),
            "8605aa3dd12dc35441095cde7cb283a339f1899894de0b0698454e0d3bdb4920")
    }

    func testTheIdChangesWithAnyChangeOfTheList() {
        let (a, b, c) = (filled(32, 1), filled(32, 2), filled(32, 3))
        let id = SealedFile.fileId([a, b, c])
        XCTAssertNotEqual(id, SealedFile.fileId([a, b]))
        XCTAssertNotEqual(id, SealedFile.fileId([b, a, c]))
        XCTAssertNotEqual(id, SealedFile.fileId([a, b, c, c]))
    }

    func testASegmentIs16MiB() {
        XCTAssertEqual(SealedFile.segmentBytes, 16 * 1024 * 1024)
    }

    func testPassesSegmentsThatCheckOutAndProvesTheWhole() throws {
        let one = filled(SealedFile.segmentBytes, 7)
        let two = filled(5, 8)
        var reader = SegmentReader(segments: [sha(one), sha(two)])
        let first = try reader.push(one)
        let second = try reader.push(two)
        XCTAssertEqual(first, one)
        XCTAssertEqual(second, two)
        try reader.finish(expectingSize: SealedFile.segmentBytes + 5, sha256: Hex.encode(sha(one + two)))
    }

    func testTakesTheOneEmptySegmentOfAnEmptyFile() throws {
        var reader = SegmentReader(segments: [sha(Data())])
        let only = try reader.push(Data())
        XCTAssertEqual(only, Data())
        try reader.finish(expectingSize: 0, sha256: Hex.encode(sha(Data())))
    }

    func testRefusesASegmentWhoseBytesAreNotItsHash() {
        var reader = SegmentReader(segments: [sha(filled(5, 1))])
        let refused = code { _ = try reader.push(filled(5, 2)) }
        XCTAssertTrue(refused.hasPrefix("TAMPERED") && refused.contains("is not the one the file lists"), refused)
    }

    func testRefusesAShortSegmentBeforeTheLastEvenOneThatMatchesItsHash() {
        let short = filled(10, 1)
        var reader = SegmentReader(segments: [sha(short), sha(short)])
        let refused = code { _ = try reader.push(short) }
        XCTAssertTrue(refused.contains("not the length"), refused)
    }

    func testRefusesAnEmptyLastSegmentAfterOthers() throws {
        let full = filled(SealedFile.segmentBytes, 1)
        var reader = SegmentReader(segments: [sha(full), sha(Data())])
        _ = try reader.push(full)
        let refused = code { _ = try reader.push(Data()) }
        XCTAssertTrue(refused.contains("not the length"), refused)
    }

    func testRefusesASegmentPastTheListAMissingOneAndAWrongSizeOrHash() throws {
        let data = filled(5, 1)
        var reader = SegmentReader(segments: [sha(data)])
        _ = try reader.push(data)
        let past = code { _ = try reader.push(data) }
        XCTAssertTrue(past.contains("has no segment 1"), past)
        var wrongSize = SegmentReader(segments: [sha(data)])
        _ = try wrongSize.push(data)
        let size = code { try wrongSize.finish(expectingSize: 6, sha256: Hex.encode(sha(data))) }
        XCTAssertTrue(size.contains("size and hash"), size)

        var twice = SegmentReader(segments: [sha(data), sha(data)])
        let missing = code { try twice.finish(expectingSize: 0, sha256: String(repeating: "00", count: 32)) }
        XCTAssertTrue(missing.contains("missing segments"), missing)

        var wrongHash = SegmentReader(segments: [sha(data)])
        _ = try wrongHash.push(data)
        let hash = code { try wrongHash.finish(expectingSize: 5, sha256: String(repeating: "00", count: 32)) }
        XCTAssertTrue(hash.contains("size and hash"), hash)
    }
}
