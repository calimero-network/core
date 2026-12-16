import Foundation
import MeroKit
import MeroKitTestSupport
import XCTest

/// The names before the glossary's keep working, as deprecated aliases of the
/// current ones.
@available(*, deprecated)
final class DeprecatedNamesTests: XCTestCase {
    func testTheOldBackendMethodsAndTypesReachTheCurrentOnes() async throws {
        let backend: any MeroAppBackend = InMemoryAppBackend()
        let founded: AppFoundedNamespace = try await backend.foundNamespace(name: "Crew")
        let team = try await backend.createSubgroup(namespaceId: founded.namespaceId, name: "general", isPublic: true)
        let instance = try await backend.createContext(
            groupId: team, applicationId: "com.example.app", name: "board", initArgs: [:])

        let namespaces: [AppNamespace] = try await backend.listNamespaces()
        XCTAssertEqual(namespaces.map(\.id), [founded.orgId])
        let subgroups: [AppSubgroup] = try await backend.listSubgroups(namespaceId: founded.orgId)
        XCTAssertEqual(subgroups.first?.contextIds, [instance])
        let contexts = try await backend.listContexts(groupId: team)
        XCTAssertEqual(contexts, [instance])
        let entries = try await backend.listContextEntries(groupId: team)
        XCTAssertEqual(entries, [AppContextEntry(id: instance, name: "board")])
        let member = try await backend.isMember(contextId: instance)
        XCTAssertTrue(member)

        try await backend.setContextName(groupId: team, contextId: instance, name: "Q3")
        let metadata = try await backend.contextMetadata(groupId: team, contextId: instance)
        XCTAssertEqual(metadata?.name, "Q3")
        try await backend.removeContext(groupId: team, contextId: instance)
        try await backend.leaveSubgroup(groupId: team)
        try await backend.deleteSubgroup(groupId: team)
        try await backend.leaveNamespace(namespaceId: founded.orgId)
    }

    func testTheOldContractNamesAreTheCurrentOnes() async throws {
        let contract: any ContextContract = SignedOutContextContract()
        let bound: any ContextContractCalling = contract.bound(to: "app")
        XCTAssertTrue(bound is BoundContextContract)
        do {
            _ = try await contract.query(contextId: "app", method: "get", args: [:])
            XCTFail("expected SignedOutError")
        } catch is SignedOutError {}
    }

    func testAnInvitationAndAJoinedOrganizationAnswerTheirOldFields() {
        let invitation = OrgInvitation(namespaceId: "org1", token: "inv_abc", contextId: "app1")
        XCTAssertEqual(invitation.namespaceId, "org1")
        XCTAssertEqual(invitation.contextId, "app1")
        let signed: SignedGroupOpenInvitation = invitation
        XCTAssertEqual(signed, invitation)
        XCTAssertEqual(AppJoinedNamespace(namespaceId: "org1", nodeURL: "u").namespaceId, "org1")
        XCTAssertEqual(AppContextEvent(contextId: "app", kind: "k").contextId, "app")
    }

    func testManageApplicationIsManagePackage() {
        XCTAssertEqual(OrgCapabilities.manageApplication, OrgCapabilities.managePackage)
        XCTAssertEqual(OrgCapabilities.manageApplication.rawValue, 1 << 4)
    }
}
