import Foundation

private let maxRateLimitWait = 30.0  // seconds: a longer Retry-After is thrown, not waited out
private let maxRateLimitTries = 4  // attempts at one request while the node answers 429 with Retry-After

extension CalimeroClient {
    /// Call `method` of `app` with `data` as the request's byte body (at most
    /// 16 MiB): the node holds it as a file and the method reads its ref. A
    /// `503` is sent again with the same key, as ``call(_:_:_:idempotencyKey:)``
    /// does, and so is a `429` that carries `Retry-After`, up to a bound.
    /// (== mero-js `callWithBody`.)
    public func callWithBody(
        app: String, method: String, args: JSONValue = [:], data: Data, idempotencyKey: String? = nil
    ) async throws -> CallResult {
        let headers = [
            "content-type": "application/octet-stream",
            "x-calimero-args": b64url(CanonicalJSON.data(args)),
            "idempotency-key": idempotencyKey ?? Self.newIdempotencyKey(),
        ]
        let path = "apps/\(Self.seg(app))/methods/\(Self.seg(method))"
        let response = try await pacing {
            try await self.retriedExchange("POST", path, body: data, headers: headers)
        }
        return try decode(CallResult.self, try await response.data())
    }

    /// Call the view `method` of `app`, which answers byte parts, and read
    /// them as each one checks out. A `429` with `Retry-After` is waited out
    /// (up to a bound) only here, before any byte arrived. `minIndex` reads
    /// on a node that applied this log index, else `503 NOT_CAUGHT_UP`.
    /// (== mero-js `viewStream`.)
    public func viewStream(
        app: String, method: String, args: JSONValue = [:], minIndex: Int? = nil
    ) async throws -> StreamedView {
        var body: [String: JSONValue] = ["method": .string(method), "args": args]
        if let minIndex {
            body["minIndex"] = .number(Double(minIndex))
            body["consistency"] = "stale"
        }
        let request = CanonicalJSON.data(.object(body))
        let response = try await pacing {
            try await self.retrying(once: false) {
                try await self.send("POST", "apps/\(Self.seg(app))/views", body: request)
            }
        }
        guard response.headers["content-type"] == streamContentType else {
            throw StreamError.badAnswer("the view answered a value, not a stream")
        }
        return StreamedView(response)
    }

    /// `operation`, again after the pause a `429` with `Retry-After` asks, a bounded number of times.
    private func pacing<T>(_ operation: () async throws -> T) async throws -> T {
        var tries = 1
        while true {
            do {
                return try await operation()
            } catch let limited as RateLimited where tries < maxRateLimitTries && limited.retryAfter <= maxRateLimitWait
            {
                tries += 1
                await sleep(limited.retryAfter)
            }
        }
    }
}
