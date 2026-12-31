import MeroKit
import XCTest

@testable import MeroKitUI

final class DescribeTests: XCTestCase {
    func testTheSentenceOfAReplicaThatIsBehindIsShown() {
        let sentence = "this replica is behind; ask another of its replicas"
        XCTAssertEqual(MeroClient.describe(UnavailableError(code: "NOT_CAUGHT_UP", message: sentence)), sentence)
        XCTAssertEqual(
            MeroClient.describe(UnavailableError(code: "TIMEOUT", message: "no commit in 10s")),
            "The cluster is unavailable (timeout). Try again shortly.")
    }
}
