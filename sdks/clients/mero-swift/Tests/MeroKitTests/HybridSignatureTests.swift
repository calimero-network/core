import Foundation
import XCTest

@testable import MeroKit

/// Core's hybrid vector (`Fixtures/hybrid/hybrid-signature-v1.json`, a copy of
/// core's `crates/identity/tests/fixtures/hybrid-signature-v1.json` that core's
/// `hybrid_vector` test holds equal): its signature verifies, and neither half
/// alone does. Port of mero-js `crypto/hybrid-signature.test.ts`; skipped where
/// CryptoKit has no ML-DSA-65.
final class HybridSignatureTests: XCTestCase {
    func testCoresHybridSignatureVerifiesOnlyWithBothHalves() throws {
        try XCTSkipUnless(HybridSignature.available, "ML-DSA-65 needs iOS 26 / macOS 26")
        let v = try MeroJSON.decode(JSONValue.self, from: try fixture("hybrid/hybrid-signature-v1.json"))
        let key = hexBytes(v["publicKey"]?.stringValue ?? "")
        let message = hexBytes(v["message"]?.stringValue ?? "")
        let signature = hexBytes(v["signature"]?.stringValue ?? "")
        XCTAssertEqual(v["scheme"]?.stringValue, HybridSignature.scheme)
        XCTAssertEqual(key.count, HybridSignature.publicKeyBytes)
        XCTAssertTrue(HybridSignature.verify(publicKey: key, message: message, signature: signature))
        for at in [0, 64 + 5] {
            var bad = signature
            bad[bad.startIndex + at] ^= 1
            XCTAssertFalse(HybridSignature.verify(publicKey: key, message: message, signature: bad), "byte \(at)")
        }
        XCTAssertFalse(HybridSignature.verify(publicKey: key, message: message, signature: signature.prefix(64)))
    }
}
