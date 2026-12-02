import CryptoKit
import Foundation
import MeroKitTestSupport
import XCTest

@testable import MeroKit

/// ``CalimeroClient/exportFile(_:_:to:)`` against ``FakeCloudNode`` holding
/// one file: the export answer and its segments through the real sealed
/// channel. Port of mero-js `client/export-file.test.ts`.
final class ExportFileTests: XCTestCase {
    private static let small = TestFile(70_000)
    private static let empty = TestFile(0)
    private static let big = TestFile(SealedFile.segmentBytes + 5)

    private var small: TestFile { Self.small }
    private var empty: TestFile { Self.empty }

    override func tearDown() {
        MockURLProtocol.reset()
        super.tearDown()
    }

    private func client() -> CalimeroClient {
        CalimeroClient(
            CalimeroClientOptions(
                baseUrl: "https://node.test", policy: CloudPolicy(allowMock: true),
                session: MockURLProtocol.makeSession(), retry: CloudRetryOptions(retries: 0)),
            sleep: { _ in })
    }

    private static func frames(_ data: Data) -> [Data] {
        stride(from: 0, to: data.count, by: 32 * 1024).map { Data(data[$0..<min(data.count, $0 + 32 * 1024)]) }
    }

    /// A node holding `file`: its export answer (changed by `change`) and its
    /// segments (each replaced by `segment`, when given).
    @discardableResult
    private func node(
        _ file: TestFile, change: @escaping @Sendable (inout [String: JSONValue]) -> Void = { _ in },
        segment: (@Sendable (Int) -> Data)? = nil, segmentAnswer: (@Sendable () -> FakeCloudAnswer)? = nil
    ) -> FakeCloudNode {
        var answer: [String: JSONValue] = [
            "app": .string(file.app), "id": .string(file.id), "size": .number(Double(file.size)),
            "sha256": .string(file.sha256), "segments": .array(file.hashes.map { .string($0) }),
        ]
        change(&answer)
        let fixed = answer
        let segments = file.segments
        let node = FakeCloudNode { request in
            if request.path.hasSuffix("/export") { return .json(.object(fixed)) }
            if let at = request.path.range(of: "/segments/") {
                if let segmentAnswer { return segmentAnswer() }
                let k = Int(request.path[at.upperBound...].prefix { $0.isNumber }) ?? 0
                return FakeCloudAnswer(status: 200, chunks: Self.frames(segment?(k) ?? segments[k]))
            }
            return .error(404, "NOT_FOUND")
        }
        node.install()
        return node
    }

    private func run(_ file: TestFile, id: String? = nil) async throws -> (ExportedFile, [Data]) {
        let sink = Sink()
        let done = try await client().exportFile(file.app, id ?? file.id, to: { sink.append($0) })
        return (done, sink.chunks)
    }

    private func refusal(_ file: TestFile, id: String? = nil) async -> String {
        do {
            _ = try await run(file, id: id)
            return "passed"
        } catch let error as ExportError {
            return "\(error.code.rawValue): \(error.message)"
        } catch {
            return "not an ExportError: \(error)"
        }
    }

    func testWritesAOneSegmentFileAndProvesIt() async throws {
        let node = node(small)
        let (done, chunks) = try await run(small)
        XCTAssertEqual(done, ExportedFile(size: small.size, sha256: small.sha256))
        XCTAssertEqual(chunks.reduce(Data(), +), small.content)
        XCTAssertEqual(
            node.requests.map { "\($0.method) \($0.path)" },
            [
                "POST /apps/\(small.app)/files/\(small.id)/export",
                "GET /apps/\(small.app)/files/\(small.id)/segments/0",
            ]
        )
        XCTAssertTrue(node.requests[0].body.isEmpty, "the export sends no body")
    }

    func testWritesAFileOfSeveralSegmentsOneSegmentAtATime() async throws {
        let big = Self.big
        node(big)
        let (done, chunks) = try await run(big)
        XCTAssertEqual(done, ExportedFile(size: big.size, sha256: big.sha256))
        XCTAssertEqual(chunks.map(\.count), [SealedFile.segmentBytes, 5])
        XCTAssertEqual(Hex.encode(SHA256.hash(data: chunks.reduce(Data(), +))), big.sha256)
    }

    func testWritesNothingForAnEmptyFile() async throws {
        node(empty)
        let (done, chunks) = try await run(empty)
        XCTAssertEqual(done, ExportedFile(size: 0, sha256: empty.sha256))
        XCTAssertEqual(chunks, [])
    }

    func testExportFileReturnsTheBytes() async throws {
        node(small)
        let bytes = try await client().exportFile(small.app, small.id)
        XCTAssertEqual(bytes, small.content)
    }

    func testRefusesASegmentWithWrongBytesBeforeAnyOfThemReachTheSink() async throws {
        var tampered = small.segments[0]
        tampered[tampered.startIndex + 3] ^= 1
        let wrong = tampered
        node(small, segment: { _ in wrong })
        let sink = Sink()
        do {
            _ = try await client().exportFile(small.app, small.id, to: { sink.append($0) })
            XCTFail("expected a refusal")
        } catch let error as ExportError {
            XCTAssertEqual(error.code, .tampered)
            XCTAssertTrue(error.message.contains("is not the one the file lists"))
        }
        XCTAssertEqual(sink.chunks, [])
    }

    func testRefusesAShortSegmentBeforeTheLast() async throws {
        let big = Self.big
        let short = Data(big.segments[0].prefix(10))
        let rest = big.segments
        node(big, segment: { $0 == 0 ? short : rest[$0] })
        let refused = await refusal(big)
        XCTAssertTrue(refused.hasPrefix("TAMPERED") && refused.contains("not the length"), refused)
    }

    func testWritesAFileAskedForByTheOldIdItHadBeforeRc41() async throws {
        let old = String(repeating: "09", count: 32)
        node(small, change: { $0["aliasOf"] = .string(old) })
        let (done, chunks) = try await run(small, id: old)
        XCTAssertEqual(done, ExportedFile(size: small.size, sha256: small.sha256))
        XCTAssertEqual(chunks.reduce(Data(), +), small.content)
        MockURLProtocol.reset()

        node(small, change: { $0["aliasOf"] = .string(String(repeating: "08", count: 32)) })
        let refused = await refusal(small, id: old)
        XCTAssertTrue(refused.hasPrefix("NOT_THE_FILE"), refused)
    }

    func testRefusesSegmentsThatAreNotTheFile() async throws {
        let n = node(small, change: { $0["segments"] = [.string(String(repeating: "07", count: 32))] })
        let refused = await refusal(small)
        XCTAssertTrue(refused.hasPrefix("NOT_THE_FILE") && refused.contains("are not the file"), refused)
        XCTAssertEqual(n.requests.count, 1)
        MockURLProtocol.reset()

        node(empty)
        let other = await refusal(empty, id: small.id)
        XCTAssertTrue(other.hasPrefix("NOT_THE_FILE"), other)
        MockURLProtocol.reset()

        let emptyId = Hex.encode(SealedFile.fileId([]))
        node(
            small,
            change: {
                $0["segments"] = []; $0["id"] = .string(emptyId)
            })
        let none = await refusal(small, id: emptyId)
        XCTAssertTrue(none.hasPrefix("NOT_THE_FILE"), none)
    }

    func testRefusesAWrongTotalSizeOrSha256() async throws {
        let wrongSize = Double(small.size + 1)
        node(small, change: { $0["size"] = .number(wrongSize) })
        let size = await refusal(small)
        XCTAssertTrue(size.hasPrefix("TAMPERED") && size.contains("size and hash"), size)
        MockURLProtocol.reset()
        node(small, change: { $0["sha256"] = .string(String(repeating: "00", count: 32)) })
        let hash = await refusal(small)
        XCTAssertTrue(hash.hasPrefix("TAMPERED") && hash.contains("size and hash"), hash)
    }

    func testTurnsAMalformedAnswerIntoBadAnswer() async throws {
        let bad: [@Sendable (inout [String: JSONValue]) -> Void] = [
            { $0["segments"] = "nope" },
            { $0["segments"] = [7] },
            { $0["segments"] = ["zz"] },
            { $0["app"] = 5 },
            { $0["id"] = nil },
            { $0["size"] = "3" },
            { $0["size"] = 1.5 },
            { $0["size"] = -1 },
            { $0["size"] = .number(pow(2, 60)) },
            { $0["sha256"] = .null },
            { $0["sha256"] = "ab" },
        ]
        for (i, change) in bad.enumerated() {
            node(small, change: change)
            let refused = await refusal(small)
            XCTAssertTrue(refused.hasPrefix("BAD_ANSWER"), "case \(i): \(refused)")
            MockURLProtocol.reset()
        }
    }

    func testLeavesTheNodesOwnRefusalAsItsTypedError() async throws {
        FakeCloudNode { _ in .error(404, "NOT_FOUND", message: "no such file") }.install()
        do {
            _ = try await client().exportFile(small.app, small.id)
            XCTFail("expected a refusal")
        } catch let error as CalimeroError {
            XCTAssertEqual(error.code, "NOT_FOUND")
        }
    }

    func testRefusesASegmentDeclaredOrStreamedPastAWholeSegment() async throws {
        node(
            small,
            segmentAnswer: {
                FakeCloudAnswer(
                    status: 200, headers: [("content-length", String(SealedFile.segmentBytes + 1))], chunks: [Data()])
            })
        let declared = await refusal(small)
        XCTAssertTrue(declared.hasPrefix("TOO_LARGE"), declared)
        MockURLProtocol.reset()

        let piece = Data(count: 64 * 1024)
        let pieces = Array(repeating: piece, count: SealedFile.segmentBytes / piece.count + 2)
        node(small, segmentAnswer: { FakeCloudAnswer(status: 200, chunks: pieces) })
        let streamed = await refusal(small)
        XCTAssertTrue(streamed.hasPrefix("TOO_LARGE"), streamed)
    }

    func testACancelledExportIsAborted() async throws {
        node(small)
        let cloud = client()
        let (app, id) = (small.app, small.id)
        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await cloud.exportFile(app, id, to: { _ in })
        }
        do {
            _ = try await task.value
            XCTFail("expected a refusal")
        } catch let error as ExportError {
            XCTAssertEqual(error.code, .aborted)
        }
    }
}

/// What a sink received.
final class Sink: @unchecked Sendable {
    private let lock = NSLock()
    private var received: [Data] = []

    func append(_ chunk: Data) {
        lock.lock()
        defer { lock.unlock() }
        received.append(chunk)
    }

    var chunks: [Data] {
        lock.lock()
        defer { lock.unlock() }
        return received
    }
}
