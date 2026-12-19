import Foundation
import MeroKit
import MeroKitUI
import XCTest

/// The app layer the sample app and the mobile apps use (``CalimeroAppBackend``)
/// against a `merod local` cluster: an organization founded for a package, a
/// team, an app instance from the package, an invitation another account
/// redeems, calls and views through the contract, events and names.
///
/// Skipped unless `MERO_E2E_NODE_URL` and `MERO_E2E_MPK` (a signed kv-store
/// `.mpk`) are set; `MERO_E2E_NODES` as for ``ClusterE2ETests``.
///
/// Named to run after ``ClusterE2ETests`` (XCTest runs classes by name): the
/// fixture package's first installer manages its origins, which that suite's
/// origin case needs to be.
final class MeroAppBackendE2ETests: XCTestCase {
    private static let env = ProcessInfo.processInfo.environment

    private func client(_ i: Int) throws -> CalimeroClient {
        guard let first = Self.env["MERO_E2E_NODE_URL"], !first.isEmpty else {
            throw XCTSkip("MERO_E2E_NODE_URL is not set")
        }
        let urls = [first] + (Self.env["MERO_E2E_NODES"] ?? "").split(separator: ",").map(String.init)
        return CalimeroClient(CalimeroClientOptions(baseUrl: urls[i % urls.count], policy: .development))
    }

    /// A new account on node `i` as an app backend for `package`; with
    /// `install`, the account first installs that signed `.mpk` (a cluster's
    /// registry would install the package on first use; a development cluster
    /// has none) and `package` is what it holds.
    private func backend(
        _ i: Int, _ name: String, package: String = "", install: Data? = nil
    ) async throws
        -> CalimeroAppBackend
    {
        let c = try client(i)
        let passkey = SoftPasskey()
        let session = try await c.signUp(passkey, name: name)
        var package = package
        if let install {
            let installed = try JSONValue(encoding: try await c.packages.upload(body: install))
            package = try XCTUnwrap(installed["package"]?.stringValue)
        }
        return CalimeroAppBackend(client: c, account: session.accountId, packageName: package, passkey: passkey)
    }

    func testRunsTheAppLayerOnAPackage() async throws {
        guard let path = Self.env["MERO_E2E_MPK"], !path.isEmpty else { throw XCTSkip("MERO_E2E_MPK is not set") }
        let alice = try await backend(0, "alice-app", install: try Data(contentsOf: URL(fileURLWithPath: path)))
        let package = alice.packageName
        let founded = try await alice.foundOrganization(name: "Team Space")
        let org = founded.orgId
        let spaces = try await alice.listOrganizations()
        XCTAssertTrue(spaces.contains { $0.id == org }, "\(spaces)")

        // A team's group id: "{org}/{team}".
        let group = try await alice.createTeam(orgId: org, name: "general", isPublic: true)
        XCTAssertTrue(group.hasPrefix("\(org)/"), group)
        let app = try await alice.createInstance(
            groupId: group, applicationId: package, name: "notes", initArgs: [:])
        let instances = try await alice.listInstances(groupId: group)
        XCTAssertEqual(instances, [app])
        let teams = try await alice.listTeams(orgId: org)
        XCTAssertTrue(teams.contains { $0.groupId == group && $0.instanceIds.contains(app) }, "\(teams)")

        _ = try await alice.contract.execute(instanceId: app, method: "set", args: ["key": "a", "value": "1"])
        let value = try await alice.contract.query(instanceId: app, method: "get", args: ["key": "a"])
        XCTAssertEqual(value, "1")
        for try await event in alice.events(instanceId: app) {
            XCTAssertEqual(event.instanceId, app)
            XCTAssertFalse(event.kind.isEmpty)
            break
        }

        try await alice.setInstanceName(groupId: group, instanceId: app, name: "Notes")
        let entries = try await alice.listInstanceEntries(groupId: group)
        XCTAssertEqual(entries.first { $0.id == app }?.name, "Notes")

        // Bob joins with an invitation and reaches the team's app.
        let invitation = try await alice.createInvitation(orgId: org)
        let bob = try await backend(1, "bob-app", package: package)
        let joined = try await bob.joinOrganization(orgId: org, invitation: invitation)
        XCTAssertEqual(joined.orgId, org)
        let reachable = try await bob.isMember(instanceId: app)
        XCTAssertTrue(reachable)
        let bobRead = try await bob.contract.query(instanceId: app, method: "get", args: ["key": "a"])
        XCTAssertEqual(bobRead, "1")
        let members = try await alice.listMembers(groupId: org)
        XCTAssertTrue(members.contains { $0.identity == bob.account }, "\(members)")

        try await alice.removeMember(groupId: org, identity: bob.account)
        try? await Task.sleep(nanoseconds: 300_000_000)
        let after = try await bob.isMember(instanceId: app)
        XCTAssertFalse(after)
    }
}
