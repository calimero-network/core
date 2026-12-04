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
