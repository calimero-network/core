import Foundation
import MeroKit
import MeroKitTestSupport
import XCTest

/// Names, blobs, leaving and members on the in-memory backend.
final class InMemoryAppBackendGapsTests: XCTestCase {
    private struct Seeded {
        let backend: InMemoryAppBackend
        let organization: String
        let group: String
        let instance: String
    }

    private func seeded() async throws -> Seeded {
        let backend = InMemoryAppBackend()
        let organization = try await backend.foundOrganization(name: "Team").orgId
        let group = try await backend.createTeam(orgId: organization, name: "boards", isPublic: true)
        let instance = try await backend.createInstance(
            groupId: group, applicationId: backend.applicationId, name: "Roadmap", initArgs: [:])
        return Seeded(backend: backend, organization: organization, group: group, instance: instance)
    }

    func testInstancesAndGroupsCarryTheirNames() async throws {
        let seed = try await seeded()
        let (backend, organization, group, instance) = (seed.backend, seed.organization, seed.group, seed.instance)

        let entries = try await backend.listInstanceEntries(groupId: group)
        XCTAssertEqual(entries, [AppInstanceEntry(id: instance, name: "Roadmap")])
        let instanceMeta = try await backend.instanceMetadata(groupId: group, instanceId: instance)
        XCTAssertEqual(instanceMeta, AppMetadata(name: "Roadmap"))
        let groupMeta = try await backend.groupMetadata(groupId: group)
        XCTAssertEqual(groupMeta?.name, "boards")
        let unknown = try await backend.groupMetadata(groupId: "nope")
        XCTAssertNil(unknown)

        try await backend.setInstanceName(groupId: group, instanceId: instance, name: "Q3")
        try await backend.setGroupName(groupId: group, name: "planning")
        try await backend.setGroupName(groupId: organization, name: "Crew")
        let renamed = try await backend.listInstanceEntries(groupId: group)
        XCTAssertEqual(renamed.first?.name, "Q3")
        let teams = try await backend.listTeams(orgId: organization)
        XCTAssertEqual(teams.first?.name, "planning")
        let organizations = try await backend.listOrganizations()
        XCTAssertEqual(organizations.first?.name, "Crew")
        do {
            try await backend.setGroupName(groupId: "nope", name: "x")
            XCTFail("an unknown group")
        } catch AccountError.invalidInput {}
    }

    func testMembersRolesAndNames() async throws {
        let seed = try await seeded()
        let (backend, organization) = (seed.backend, seed.organization)
        let bob = String(repeating: "b0", count: 32)
        let founder = try await backend.listMembers(groupId: organization)
        XCTAssertEqual(founder, [AppMember(identity: backend.account, role: "Admin")])
        XCTAssertTrue(founder[0].isAdmin)

        backend.groupMembers[organization, default: []].append(AppMember(identity: bob, role: "Member", name: "Bob"))
        try await backend.setMemberName(groupId: organization, name: "Ana")
        try await backend.setMemberRole(groupId: organization, identity: bob, role: .readOnly)
        var members = try await backend.listMembers(groupId: organization)
        XCTAssertEqual(
            members,
            [
                AppMember(identity: backend.account, role: "Admin", name: "Ana"),
                AppMember(identity: bob, role: "ReadOnly", name: "Bob"),
            ])

        try await backend.removeMember(groupId: organization, identity: bob)
        members = try await backend.listMembers(groupId: organization)
        XCTAssertEqual(members.map(\.identity), [backend.account])
        do {
            try await backend.setMemberRole(groupId: organization, identity: bob, role: .admin)
            XCTFail("not a member any more")
        } catch AccountError.invalidInput {}
    }

    func testJoiningMakesTheAccountAMember() async throws {
        let backend = InMemoryAppBackend()
        let organization = String(repeating: "7d", count: 32)
        _ = try await backend.joinOrganization(
            orgId: organization, invitation: InMemoryAppBackend.invitation(orgId: organization))
        let members = try await backend.listMembers(groupId: organization)
        XCTAssertEqual(members, [AppMember(identity: backend.account, role: "Member")])
    }

    func testLeavingAndDeleting() async throws {
        let seed = try await seeded()
        let (backend, organization, group, instance) = (seed.backend, seed.organization, seed.group, seed.instance)
        try await backend.leaveTeam(groupId: group)
        var member = try await backend.isMember(instanceId: instance)
        XCTAssertFalse(member, "leaving a team leaves its instances")
        var teams = try await backend.listTeams(orgId: organization)
        XCTAssertEqual(teams.map(\.groupId), [group], "an open team stays listed")

        try await backend.joinInstance(instanceId: instance)
        try await backend.removeInstance(groupId: group, instanceId: instance)
        let left = try await backend.listInstances(groupId: group)
        XCTAssertEqual(left, [])
        member = try await backend.isMember(instanceId: instance)
        XCTAssertFalse(member)

        try await backend.deleteTeam(groupId: group)
        teams = try await backend.listTeams(orgId: organization)
        XCTAssertEqual(teams, [])

        try await backend.leaveOrganization(orgId: organization)
        let organizations = try await backend.listOrganizations()
        XCTAssertEqual(organizations, [])
        XCTAssertEqual(backend.groupMembers[organization], [])
        XCTAssertTrue(backend.log.contains("leaveOrganization \(organization)"))
    }

    func testABackendOfAnAppsOwnRefusesTheNewCallsByName() async {
        let backend = MinimalBackend()
        do {
            _ = try await backend.listMembers(groupId: "g")
            XCTFail("expected a refusal")
        } catch let error as MeroInstanceBackendUnsupported {
            XCTAssertEqual(error.method, "listMembers")
        } catch {
            XCTFail("\(error)")
        }
    }

    func testABoundContractIsWhatAGeneratedClientCalls() {
        let calling: any InstanceContractCalling = RecordingInstanceContract().bound(to: "ctx")
        XCTAssertEqual((calling as? BoundInstanceContract)?.instanceId, "ctx")
    }
}

/// A backend written before the names, blobs and members calls: the defaults keep it conforming.
private struct MinimalBackend: MeroInstanceBackend {
    let account = ""
    var contract: any InstanceContract { SignedOutInstanceContract() }
    let hasRelay = false
    let canSubscribe = false
    func listOrganizations() async throws -> [Organization] { [] }
    func listTeams(orgId: String) async throws -> [Team] { [] }
    func listInstances(groupId: String) async throws -> [String] { [] }
    func isMember(instanceId: String) async throws -> Bool { false }
    func joinInstance(instanceId: String) async throws {}
    func foundOrganization(name: String) async throws -> AppFoundedOrganization {
        AppFoundedOrganization(orgId: "", haEnabled: false)
    }
    func createTeam(orgId: String, name: String, isPublic: Bool) async throws -> String { "" }
    func createInstance(
        groupId: String, applicationId: String, name: String, initArgs: JSONValue
    ) async throws
        -> String
    { "" }
    func createInvitation(orgId: String) async throws -> SignedGroupOpenInvitation {
        InMemoryAppBackend.invitation(orgId: orgId)
    }
    func joinOrganization(orgId: String, invitation: SignedGroupOpenInvitation) async throws -> AppJoinedOrganization {
        AppJoinedOrganization(orgId: orgId, published: false, nodeURL: "")
    }
    func events(instanceId: String) -> AsyncThrowingStream<AppInstanceEvent, Error> {
        AsyncThrowingStream { $0.finish() }
    }
}
