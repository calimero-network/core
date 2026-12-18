import Foundation
import MeroKit
import XCTest

/// An invitation reads and writes only the current payload keys.
final class OrgInvitationTests: XCTestCase {
    func testAPayloadWithOnlyThe0xKeysDoesNotDecode() {
        let payload = #"{"invitation":"inv_abc","namespaceId":"org1","contextId":"app1","name":"Acme"}"#
        XCTAssertThrowsError(try JSONDecoder().decode(OrgInvitation.self, from: Data(payload.utf8)))
    }

    func testTheCurrentKeysDecode() throws {
        let payload = #"{"invitation":"inv_abc","orgId":"org1","instanceId":"app1","name":"Acme"}"#
        let invitation = try JSONDecoder().decode(OrgInvitation.self, from: Data(payload.utf8))
        XCTAssertEqual(invitation, OrgInvitation(orgId: "org1", token: "inv_abc", instanceId: "app1", name: "Acme"))
    }

    func testItWritesOnlyTheCurrentKeys() throws {
        let invitation = OrgInvitation(orgId: "org1", token: "inv_abc", instanceId: "app1", name: "Acme")
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(invitation)) as? [String: Any]
        XCTAssertEqual(object?["orgId"] as? String, "org1")
        XCTAssertEqual(object?["instanceId"] as? String, "app1")
        XCTAssertNil(object?["namespaceId"])
        XCTAssertNil(object?["contextId"])
    }

    func testAPayloadWithNoOrganizationDoesNotDecode() {
        let payload = Data(#"{"invitation":"inv_abc"}"#.utf8)
        XCTAssertThrowsError(try JSONDecoder().decode(OrgInvitation.self, from: payload))
    }
}
