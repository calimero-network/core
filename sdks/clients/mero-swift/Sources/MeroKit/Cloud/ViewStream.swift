import Foundation

/// A view read as a stream: ``bytes`` yields each part as it checks out (a
/// whole segment against its stored hash, ranged bytes only by the closing
/// hash), so what it yielded may be a prefix until it finishes. If it throws,
/// discard what it yielded. (== mero-js `StreamedView`.)
public final class StreamedView: @unchecked Sendable {
    public let bytes: AsyncThrowingStream<Data, Error>
    private let lock = NSLock()
    private var proven: StreamSummary?

    /// The size and SHA-256 the trailer proved; `nil` until ``bytes`` finished whole.
    public var summary: StreamSummary? {
        lock.lock()
        defer { lock.unlock() }
        return proven
    }

    init(_ response: SealedResponse) {
        let (stream, continuation) = AsyncThrowingStream<Data, Error>.makeStream()
        bytes = stream
        let task = Task { [weak self] in
            var reader = StreamReader()
            do {
                for try await chunk in response.body {
                    for part in try reader.push(chunk) { continuation.yield(part) }
                }
                let summary = try reader.finish()
                self?.prove(summary)
                continuation.finish()
            } catch {
                continuation.finish(throwing: error)
            }
        }
        continuation.onTermination = { _ in task.cancel() }
    }

    private func prove(_ summary: StreamSummary) {
        lock.lock()
        proven = summary
        lock.unlock()
    }
}
