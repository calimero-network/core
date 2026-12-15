import Foundation
import MeroKit
import XCTest

/// An invitation reads the payload keys of 0.x links as well as the current
/// ones, and writes the current ones.
final class OrgInvitationTests: XCTestCase {
    private let legacy = #"{"invitation":"inv_abc","namespaceId":"org1","contextId":"app1","name":"Acme"}"#

    func testA0xPayloadDecodes() throws {
        let invitation = try JSONDecoder().decode(OrgInvitation.self, from: Data(legacy.utf8))
        XCTAssertEqual(invitation, OrgInvitation(orgId: "org1", token: "inv_abc", instanceId: "app1", name: "Acme"))
    }

    func testA0xPayloadWithoutAnInstanceDecodes() throws {
        let payload = #"{"invitation":"inv_abc","namespaceId":"org1"}"#
        let invitation = try JSONDecoder().decode(OrgInvitation.self, from: Data(payload.utf8))
        XCTAssertEqual(invitation, OrgInvitation(orgId: "org1", token: "inv_abc"))
    }

    func testTheCurrentKeysWinOverTheOldOnes() throws {
        let payload = #"{"invitation":"inv_abc","orgId":"new","instanceId":"i","namespaceId":"old","contextId":"c"}"#
        let invitation = try JSONDecoder().decode(OrgInvitation.self, from: Data(payload.utf8))
        XCTAssertEqual(invitation, OrgInvitation(orgId: "new", token: "inv_abc", instanceId: "i"))
    }

    func testItEncodesTheCurrentKeysOnly() throws {
        let invitation = OrgInvitation(orgId: "org1", token: "inv_abc", instanceId: "app1", name: "Acme")
        let json = String(decoding: try JSONEncoder().encode(invitation), as: UTF8.self)
        XCTAssertTrue(json.contains("\"orgId\""))
        XCTAssertTrue(json.contains("\"instanceId\""))
        XCTAssertFalse(json.contains("namespaceId"))
        XCTAssertFalse(json.contains("contextId"))
    }

    func testAPayloadWithNoOrganizationDoesNotDecode() {
        let payload = Data(#"{"invitation":"inv_abc"}"#.utf8)
        XCTAssertThrowsError(try JSONDecoder().decode(OrgInvitation.self, from: payload))
    }
}
