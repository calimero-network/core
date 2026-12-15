import Foundation
import MeroKit
import XCTest

/// An invitation reads and writes both the current payload keys and the 0.x
/// ones, for the deprecation window.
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

    func testItWritesBothKeySetsSoA0xReaderReadsIt() throws {
        let invitation = OrgInvitation(orgId: "org1", token: "inv_abc", instanceId: "app1", name: "Acme")
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(invitation)) as? [String: Any]
        XCTAssertEqual(object?["orgId"] as? String, "org1")
        XCTAssertEqual(object?["instanceId"] as? String, "app1")
        XCTAssertEqual(object?["namespaceId"] as? String, "org1")
        XCTAssertEqual(object?["contextId"] as? String, "app1")
    }

    func testALinkWrittenNowDecodesWithOnlyThe0xKeys() throws {
        struct Old0x: Decodable {
            let invitation: String
            let namespaceId: String
            let contextId: String?
        }
        let code = try OrgInvitation(orgId: "org1", token: "inv_abc", instanceId: "app1").encoded()
        let old = try InviteCodec.decode(Old0x.self, from: code)
        XCTAssertEqual(old.invitation, "inv_abc")
        XCTAssertEqual(old.namespaceId, "org1")
        XCTAssertEqual(old.contextId, "app1")
    }

    func testAPayloadWithNoOrganizationDoesNotDecode() {
        let payload = Data(#"{"invitation":"inv_abc"}"#.utf8)
        XCTAssertThrowsError(try JSONDecoder().decode(OrgInvitation.self, from: payload))
    }
}
