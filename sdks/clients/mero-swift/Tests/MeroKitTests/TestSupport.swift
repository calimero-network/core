import Foundation

@testable import MeroKit

/// A file of `Fixtures/`, the vectors the tests share with the other clients.
func fixture(_ name: String) throws -> Data {
    guard let root = Bundle.module.resourceURL else { throw CocoaError(.fileNoSuchFile) }
    return try Data(contentsOf: root.appendingPathComponent("Fixtures/\(name)"))
}

func hexBytes(_ value: String) -> Data {
    // swiftlint:disable:next force_try
    try! Hex.decodeUnsized(value, label: "vector")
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
