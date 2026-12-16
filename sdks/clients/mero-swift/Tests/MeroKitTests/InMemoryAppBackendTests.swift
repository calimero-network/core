import Foundation
import MeroKit
import MeroKitTestSupport
import XCTest

/// The in-memory backend apps test their view models against behaves like a
/// relay as far as a view model can tell.
final class InMemoryAppBackendTests: XCTestCase {
    func testFoundingThenCreatingFillsTheListings() async throws {
        let backend = InMemoryAppBackend()
        let founded = try await backend.foundOrganization(name: "Team")
        let group = try await backend.createTeam(orgId: founded.orgId, name: "general", isPublic: true)
        let instance = try await backend.createInstance(
            groupId: group, applicationId: backend.applicationId, name: "general", initArgs: ["name": "general"])

        let organizations = try await backend.listOrganizations()
        XCTAssertEqual(organizations.map(\.id), [founded.orgId])
        XCTAssertEqual(organizations.first?.name, "Team")
        XCTAssertEqual(founded.orgId.count, 64)
        XCTAssertTrue(founded.haEnabled)
        let teams = try await backend.listTeams(orgId: founded.orgId)
        XCTAssertEqual(teams, [Team(groupId: group, name: "general", instanceIds: [instance])])
        let inGroup = try await backend.listInstances(groupId: group)
        XCTAssertEqual(inGroup, [instance])
        let member = try await backend.isMember(instanceId: instance)
        XCTAssertTrue(member, "the creator is a member of what it creates")
        XCTAssertEqual(backend.publicTeams, [group])
        XCTAssertEqual(backend.initArgs[instance], ["name": "general"])
        XCTAssertEqual(
            backend.log,
            [
                "foundOrganization Team", "createTeam \(founded.orgId) general open",
                "createInstance \(group) \(backend.applicationId) general", "listOrganizations",
                "listTeams \(founded.orgId)", "listInstances \(group)", "isMember \(instance)",
            ])
    }

    func testJoiningGivesARelaylessAccountItsRelay() async throws {
        let backend = InMemoryAppBackend()
        backend.hasRelay = false
        let organization = String(repeating: "7d", count: 32)
        do {
            _ = try await backend.contract.query(instanceId: "c", method: "get", args: [:])
            XCTFail("a relayless contract refuses")
        } catch is SignedOutError {}

        let invitation = InMemoryAppBackend.invitation(orgId: organization)
        let joined = try await backend.joinOrganization(orgId: organization, invitation: invitation)

        XCTAssertTrue(joined.published)
        XCTAssertEqual(joined.relayURL, "https://relay.test")
        XCTAssertTrue(backend.hasRelay)
        let ids = try await backend.listOrganizations().map(\.id)
        XCTAssertEqual(ids, [organization])
        XCTAssertEqual(invitation.orgId, organization)
    }

    func testJoiningAnInstanceMakesTheAccountAMember() async throws {
        let backend = InMemoryAppBackend()
        let before = try await backend.isMember(instanceId: "ctx")
        try await backend.joinInstance(instanceId: "ctx")
        let after = try await backend.isMember(instanceId: "ctx")
        XCTAssertFalse(before)
        XCTAssertTrue(after)
    }

    func testFailureFailsEveryAdminCall() async {
        let backend = InMemoryAppBackend()
        backend.failure = URLError(.notConnectedToInternet)
        do {
            _ = try await backend.listOrganizations()
            XCTFail("expected the failure")
        } catch {
            XCTAssertEqual((error as? URLError)?.code, .notConnectedToInternet)
        }
        XCTAssertEqual(backend.log, ["listOrganizations"])
    }

    func testEmittedEventsReachTheirInstancesStreamOnly() async throws {
        let backend = InMemoryAppBackend()
        let stream = backend.events(instanceId: "a")
        backend.emit(AppInstanceEvent(instanceId: "b", kind: "StateMutation"))
        backend.emit(AppInstanceEvent(instanceId: "a", kind: "StateMutation"))
        backend.finishEvents()

        var seen: [AppInstanceEvent] = []
        for try await event in stream { seen.append(event) }
        XCTAssertEqual(seen, [AppInstanceEvent(instanceId: "a", kind: "StateMutation")])
    }

    func testNoStreamWithoutASubscription() async throws {
        let backend = InMemoryAppBackend()
        backend.canSubscribe = false
        var count = 0
        for try await _ in backend.events(instanceId: "a") { count += 1 }
        XCTAssertEqual(count, 0)
    }
}
