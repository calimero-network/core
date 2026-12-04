import Foundation
import MeroKitTestSupport
import XCTest

@testable import MeroKit

/// ``CalimeroClient/callWithBody(app:method:args:data:idempotencyKey:)`` and
/// ``CalimeroClient/viewStream(app:method:args:minIndex:)`` against a
/// ``FakeCloudNode``. Port of mero-js `call-body.test.ts` and `view-stream.test.ts`.
final class CallBodyTests: XCTestCase {
    private let sleeps = Box<[Double]>([])
    private let answer: JSONValue = ["index": 7, "result": ["file": "f1"], "events": []]

    override func tearDown() {
        MockURLProtocol.reset()
        super.tearDown()
    }

    private func client() -> CalimeroClient {
        let sleeps = self.sleeps
        return CalimeroClient(
            CalimeroClientOptions(
                baseUrl: "https://node.test", policy: CloudPolicy(allowMock: true),
                session: MockURLProtocol.makeSession(), retry: CloudRetryOptions(retries: 3)),
            sleep: { seconds in sleeps.update { $0.append(seconds) } })
    }

    private func limited(after: String?) -> FakeCloudAnswer {
        var headers = [("content-type", "application/json")]
        if let after { headers.append(("retry-after", after)) }
        return FakeCloudAnswer(
            status: 429, headers: headers, chunks: [Data(#"{"error":"TOO_MANY_REQUESTS","message":"slow down"}"#.utf8)])
    }

    private func streamAnswer() throws -> FakeCloudAnswer {
        let vectors = try JSONDecoder().decode(
            [String: [[String: JSONValue]]].self, from: try fixture("streams/stream-vectors.json"))["vectors"]!
        let wire = hexBytes(vectors[0]["wire"]!.stringValue!)
        return FakeCloudAnswer(
            status: 200, headers: [("content-type", streamContentType)],
            chunks: stride(from: 0, to: wire.count, by: 50).map { wire.subdata(in: $0..<min($0 + 50, wire.count)) })
    }

    func testCallsWithTheBytesAsTheBodyAndTheArgsInAHeader() async throws {
        let node = FakeCloudNode { _ in .json(self.answer) }
        node.install()
        let payload = Data([0, 1, 2, 255])
        let result = try await client().callWithBody(
            app: "a1", method: "upload", args: ["name": "x"], data: payload, idempotencyKey: "k1")
        XCTAssertEqual(result.index, 7)
        XCTAssertEqual(result.result?["file"], "f1")
        let seen = try XCTUnwrap(node.requests.last)
        XCTAssertEqual(seen.method, "POST")
        XCTAssertEqual(seen.path, "/apps/a1/methods/upload")
        XCTAssertEqual(seen.body, payload)
        XCTAssertEqual(seen.headers["content-type"], "application/octet-stream")
        XCTAssertEqual(seen.headers["idempotency-key"], "k1")
        let args = try XCTUnwrap(seen.headers["x-calimero-args"])
        XCTAssertFalse(args.contains("="), "base64url without padding")
        XCTAssertEqual(try MeroJSON.decode(JSONValue.self, from: try fromB64url(args)), ["name": "x"])
    }

    func testRetriesABytesUnavailableWithTheSameKeyAndBody() async throws {
        let attempts = Box(0)
        let node = FakeCloudNode { _ in
            attempts.update { $0 += 1 }
            return attempts.get < 3 ? .error(503, "BYTES_UNAVAILABLE") : .json(self.answer)
        }
        node.install()
        let payload = Data("bytes".utf8)
        _ = try await client().callWithBody(app: "a1", method: "upload", data: payload)
        let seen = node.requests.filter { $0.path == "/apps/a1/methods/upload" }
        XCTAssertEqual(seen.count, 3)
        XCTAssertEqual(Set(seen.compactMap { $0.headers["idempotency-key"] }).count, 1)
        XCTAssertTrue(seen[0].headers["idempotency-key"]?.hasPrefix("node:c-") == true)
        XCTAssertEqual(Set(seen.map(\.body)), [payload])
    }

    func testWaitsOutA429WithRetryAfterAndRetriesWithTheSameKey() async throws {
        let attempts = Box(0)
        let node = FakeCloudNode { _ in
            attempts.update { $0 += 1 }
            return attempts.get < 3 ? self.limited(after: "2") : .json(self.answer)
        }
        node.install()
        _ = try await client().callWithBody(app: "a1", method: "upload", data: Data([1]))
        XCTAssertEqual(sleeps.get, [2, 2])
        let keys = node.requests.filter { $0.path == "/apps/a1/methods/upload" }.compactMap {
            $0.headers["idempotency-key"]
        }
        XCTAssertEqual(keys.count, 3)
        XCTAssertEqual(Set(keys).count, 1)
    }

    func testThrowsA429WithoutRetryAfterAtOnce() async throws {
        let node = FakeCloudNode { _ in self.limited(after: nil) }
        node.install()
        do {
            _ = try await client().callWithBody(app: "a1", method: "upload", data: Data([1]))
            XCTFail("expected a refusal")
        } catch let error as CalimeroError {
            XCTAssertEqual(error.status, 429)
            XCTAssertFalse(error is RateLimited)
        }
        XCTAssertEqual(node.requests.filter { $0.path == "/apps/a1/methods/upload" }.count, 1)
        XCTAssertEqual(sleeps.get, [])
    }

    func testStopsAfterTheBoundedTriesAndRefusesAWaitPastTheLongest() async throws {
        let node = FakeCloudNode { _ in self.limited(after: "1") }
        node.install()
        do {
            _ = try await client().callWithBody(app: "a1", method: "upload", data: Data([1]))
            XCTFail("expected a refusal")
        } catch let error as RateLimited {
            XCTAssertEqual(error.retryAfter, 1)
        }
        XCTAssertEqual(node.requests.filter { $0.path == "/apps/a1/methods/upload" }.count, 4)

        node.setHandler { _ in self.limited(after: "3600") }
        sleeps.update { $0 = [] }
        do {
            _ = try await client().callWithBody(app: "a1", method: "upload", data: Data([1]))
            XCTFail("expected a refusal")
        } catch is RateLimited {}
        XCTAssertEqual(sleeps.get, [])
    }

    func testStreamsAViewAsItVerifies() async throws {
        let stream = try streamAnswer()
        let node = FakeCloudNode { _ in stream }
        node.install()
        let view = try await client().viewStream(app: "a1", method: "read", args: ["n": 1], minIndex: 5)
        XCTAssertNil(view.summary, "nothing is proven before the bytes are read")
        var got = Data()
        for try await part in view.bytes { got.append(part) }
        XCTAssertEqual(got, Data("hello worldbcd".utf8))
        XCTAssertEqual(view.summary?.size, 14)
        XCTAssertEqual(view.summary?.sha256, "84ea40f61e58e9f1818eb3c5bce0a6c6884b177d63786b4178b8acfd21402591")
        let sent = try XCTUnwrap(node.requests.last?.json)
        XCTAssertEqual(node.requests.last?.path, "/apps/a1/views")
        XCTAssertEqual(sent["method"], "read")
        XCTAssertEqual(sent["minIndex"], 5)
        XCTAssertEqual(sent["consistency"], "stale")
    }

    func testRefusesAViewThatAnswersAValue() async throws {
        let node = FakeCloudNode { _ in .json(["index": 1, "result": "x"]) }
        node.install()
        do {
            _ = try await client().viewStream(app: "a1", method: "read")
            XCTFail("expected a refusal")
        } catch let error as StreamError {
            XCTAssertEqual(error, .badAnswer("the view answered a value, not a stream"))
        }
    }

    func testFailsAStreamCutShortAndSetsNoSummary() async throws {
        var cut = try streamAnswer()
        cut.chunks.removeLast()
        let answer = cut
        let node = FakeCloudNode { _ in answer }
        node.install()
        let view = try await client().viewStream(app: "a1", method: "read")
        do {
            for try await _ in view.bytes {}
            XCTFail("expected the stream to fail")
        } catch let error as StreamError {
            guard case .tampered = error else { return XCTFail("\(error)") }
        }
        XCTAssertNil(view.summary)
    }

    func testRetriesA429OnlyBeforeAnyByteWasYielded() async throws {
        let attempts = Box(0)
        let stream = try streamAnswer()
        let node = FakeCloudNode { _ in
            attempts.update { $0 += 1 }
            return attempts.get == 1 ? self.limited(after: "1") : stream
        }
        node.install()
        let view = try await client().viewStream(app: "a1", method: "read")
        for try await _ in view.bytes {}
        XCTAssertEqual(attempts.get, 2)
        XCTAssertEqual(sleeps.get, [1])
        XCTAssertNotNil(view.summary)
    }
}
