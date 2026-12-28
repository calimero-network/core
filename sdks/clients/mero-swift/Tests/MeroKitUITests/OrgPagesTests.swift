import Foundation
import MeroKit
import XCTest

@testable import MeroKitUI

/// `GET /orgs/{org}` answers its members a page at a time (the caller on each);
/// `fetchOrg` reads them all (`wholeOrg`).
final class OrgPagesTests: XCTestCase {
    private func page(_ members: [String], next: String?) -> JSONValue {
        var answer: [String: JSONValue] = [
            "orgId": "org-1",
            "teams": ["t1": ["name": "design"]],
            "members": .object(Dictionary(uniqueKeysWithValues: (["me"] + members).map { ($0, "member") })),
            "capabilities": .object(Dictionary(uniqueKeysWithValues: members.map { ($0, 1) })),
            "memberMetadata": .object(Dictionary(uniqueKeysWithValues: members.map { ($0, ["name": .string($0)]) })),
            "allApps": .array(members.map { .string($0) }),
        ]
        answer["next"] = next.map { .string($0) } ?? .null
        return .object(answer)
    }

    func testReadsEveryPageOfAnOrganization() async throws {
        var asked: [String?] = []
        let org = try await wholeOrg { cursor in
            asked.append(cursor)
            return cursor == nil ? self.page(["a", "b"], next: "b") : self.page(["c"], next: nil)
        }
        XCTAssertEqual(asked, [nil, "b"])
        XCTAssertEqual(org["members"]?.objectValue?.keys.sorted(), ["a", "b", "c", "me"])
        XCTAssertEqual(org["capabilities"]?.objectValue?.keys.sorted(), ["a", "b", "c"])
        XCTAssertEqual(org["memberMetadata"]?.objectValue?.keys.sorted(), ["a", "b", "c"])
        XCTAssertEqual(org["allApps"], ["a", "b", "c"])
        XCTAssertEqual(org["teams"], ["t1": ["name": "design"]])
        XCTAssertEqual(org["next"], .null)
    }

    func testAOnePageOrganizationIsReadOnce() async throws {
        var asked = 0
        let org = try await wholeOrg { _ in
            asked += 1
            return self.page(["a"], next: nil)
        }
        XCTAssertEqual(asked, 1)
        XCTAssertEqual(org, page(["a"], next: nil))
    }

    func testARepeatedCursorIsAnError() async {
        do {
            _ = try await wholeOrg { _ in self.page(["a"], next: "a") }
            XCTFail("a node that repeats its cursor would be read forever")
        } catch {}
    }
}
