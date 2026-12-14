import Foundation
import MeroKit

// In-memory stand-ins for an app's delegated session, so an app's view models
// are unit-testable with no relay, no cloud and no wallet. (== Kotlin
// mero-testkit `InMemoryAppBackend` / `RecordingInstanceContract`.)

/// One contract call a ``RecordingInstanceContract`` saw.
public struct RecordedContractCall: Equatable, Sendable {
    public enum Path: String, Sendable {
        case query
        case execute
    }

    public let path: Path
    public let instanceId: String
    public let method: String
    /// The arguments as a ``JSONValue``: an integer beyond 2^53 has lost
    /// digits here; ``argsJSON`` has them all.
    public let args: JSONValue
    /// The arguments exactly as sent, for a call made with JSON bytes
    /// (``InstanceContract/query(instanceId:method:argsJSON:)``, as a
    /// ``BoundInstanceContract`` makes it); `nil` for a ``JSONValue`` call.
    public let argsJSON: Data?

    public init(path: Path, instanceId: String, method: String, args: JSONValue, argsJSON: Data? = nil) {
        self.path = path
        self.instanceId = instanceId
        self.method = method
        self.args = args
        self.argsJSON = argsJSON
    }
}

/// A ``InstanceContract`` that records every call and answers from a handler
/// (`null` by default). Script the app's contract in the handler, by method.
///
/// A call with JSON bytes (what a ``BoundInstanceContract`` makes) is recorded
/// with its exact bytes (``RecordedContractCall/argsJSON``) and answered by
/// the raw handler when one is set (``setRawHandler(_:)``), byte for byte;
/// else by the handler, through ``JSONValue``.
public final class RecordingInstanceContract: InstanceContract, @unchecked Sendable {
    public typealias Handler = @Sendable (RecordedContractCall) throws -> JSONValue?
    /// Answers a byte-level call with the return value's JSON, or `nil` to
    /// leave it to the ``Handler``.
    public typealias RawHandler = @Sendable (RecordedContractCall) throws -> Data?

    private let lock = NSLock()
    private var recorded: [RecordedContractCall] = []
    private var handler: Handler
    private var rawHandler: RawHandler?

    public init(handler: @escaping Handler = { _ in .null }) {
        self.handler = handler
    }

    /// Every call so far, in order.
    public var calls: [RecordedContractCall] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    /// The calls to `method`.
    public func calls(_ method: String) -> [RecordedContractCall] {
        calls.filter { $0.method == method }
    }

    public func setHandler(_ handler: @escaping Handler) {
        lock.lock()
        defer { lock.unlock() }
        self.handler = handler
    }

    /// Answer byte-level calls with exact JSON (an integer beyond 2^53 kept).
    public func setRawHandler(_ handler: RawHandler?) {
        lock.lock()
        defer { lock.unlock() }
        rawHandler = handler
    }

    public func reset() {
        lock.lock()
        defer { lock.unlock() }
        recorded.removeAll()
    }

    public func query(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        try record(RecordedContractCall(path: .query, instanceId: instanceId, method: method, args: args))
    }

    public func execute(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        try record(RecordedContractCall(path: .execute, instanceId: instanceId, method: method, args: args))
    }

    public func query(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        try recordRaw(.query, instanceId, method, argsJSON)
    }

    public func execute(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        try recordRaw(.execute, instanceId, method, argsJSON)
    }

    private func recordRaw(
        _ path: RecordedContractCall.Path, _ instanceId: String, _ method: String, _ argsJSON: Data
    ) throws -> Data {
        let args = (try? JSONDecoder().decode(JSONValue.self, from: argsJSON)) ?? .null
        let call = RecordedContractCall(
            path: path, instanceId: instanceId, method: method, args: args, argsJSON: argsJSON)
        lock.lock()
        recorded.append(call)
        let raw = rawHandler
        let current = handler
        lock.unlock()
        if let answer = try raw?(call) { return answer }
        return CanonicalJSON.data(try current(call) ?? .null)
    }

    private func record(_ call: RecordedContractCall) throws -> JSONValue? {
        lock.lock()
        recorded.append(call)
        let current = handler
        lock.unlock()
        return try current(call)
    }
}

/// A ``MeroInstanceBackend`` that keeps its organizations, teams, instances and
/// memberships in memory, and whose contract is a ``RecordingInstanceContract``.
///
/// It behaves like the relay as far as a view model can tell: founding adds a
/// organization, creating a team or an instance adds it (the creator is a
/// member of an instance it creates), joining an instance makes the account a
/// member, and redeeming an invitation adds the organization and gives a
/// relayless account its relay. Names and members behave the same way:
/// the founder or creator of a group is its `Admin`, a joiner a `Member`;
/// leaving or deleting takes the instances with it. Seed state with the `organizations`,
/// `teams`, `members`, `instanceNames` and `groupMembers` properties; make every admin-side call fail with ``failure``;
/// push live events with ``emit(_:)``. ``log`` lists what was asked, in order.
public final class InMemoryAppBackend: MeroInstanceBackend, @unchecked Sendable {
    public let account: String
    public let recording: RecordingInstanceContract

    private let lock = NSLock()
    private var state = State()

    private struct State {
        var hasRelay = true
        var canSubscribe = true
        var applicationId = String(repeating: "ap", count: 32)
        var failure: Error?
        var haEnabled = true
        var joinRelayURL = "https://relay.test"
        var organizations: [Organization] = []
        var teams: [String: [Team]] = [:]
        var rootInstances: [String: [String]] = [:]
        var members: Set<String> = []
        var publicTeams: Set<String> = []
        var initArgs: [String: JSONValue] = [:]
        var instanceNames: [String: String] = [:]
        var groupData: [String: [String: String]] = [:]
        var groupMembers: [String: [AppMember]] = [:]
        var log: [String] = []
        var next = 0
        var streams:
            [UUID: (instanceId: String, continuation: AsyncThrowingStream<AppInstanceEvent, Error>.Continuation)] =
                [:]
    }

    public init(
        account: String = String(repeating: "ab", count: 32),
        contract: RecordingInstanceContract = RecordingInstanceContract()
    ) {
        self.account = account
        self.recording = contract
    }

    // MARK: Scripted state

    /// The contract: ``recording``, or ``SignedOutInstanceContract`` while ``hasRelay`` is false.
    public var contract: any InstanceContract { hasRelay ? recording : SignedOutInstanceContract() }
    public var hasRelay: Bool {
        get { read { $0.hasRelay } }
        set { write { $0.hasRelay = newValue } }
    }
    public var canSubscribe: Bool {
        get { read { $0.canSubscribe } }
        set { write { $0.canSubscribe = newValue } }
    }
    /// The application a founded or joined organization runs.
    public var applicationId: String {
        get { read { $0.applicationId } }
        set { write { $0.applicationId = newValue } }
    }
    /// Thrown by every call but ``events(instanceId:)`` and the contract while set.
    public var failure: Error? {
        get { read { $0.failure } }
        set { write { $0.failure = newValue } }
    }
    /// What ``foundOrganization(name:)`` reports about hosting.
    public var haEnabled: Bool {
        get { read { $0.haEnabled } }
        set { write { $0.haEnabled = newValue } }
    }
    /// The relay ``joinOrganization(orgId:invitation:)`` reports.
    public var joinRelayURL: String {
        get { read { $0.joinRelayURL } }
        set { write { $0.joinRelayURL = newValue } }
    }
    public var organizations: [Organization] {
        get { read { $0.organizations } }
        set { write { $0.organizations = newValue } }
    }
    /// Teams by organization id.
    public var teams: [String: [Team]] {
        get { read { $0.teams } }
        set { write { $0.teams = newValue } }
    }
    /// Instances directly in a group that is not a listed team (an organization's root), by group id.
    public var rootInstances: [String: [String]] {
        get { read { $0.rootInstances } }
        set { write { $0.rootInstances = newValue } }
    }
    /// The instances the account is a member of.
    public var members: Set<String> {
        get { read { $0.members } }
        set { write { $0.members = newValue } }
    }
    /// The teams created open.
    public var publicTeams: Set<String> { read { $0.publicTeams } }
    /// The `initArgs` each created instance was given, by instance id.
    public var initArgs: [String: JSONValue] { read { $0.initArgs } }
    /// Instance names (instance metadata), by instance id.
    public var instanceNames: [String: String] {
        get { read { $0.instanceNames } }
        set { write { $0.instanceNames = newValue } }
    }
    /// The members of each organization and team, by group id.
    public var groupMembers: [String: [AppMember]] {
        get { read { $0.groupMembers } }
        set { write { $0.groupMembers = newValue } }
    }
    /// What was asked, in order: `"foundOrganization Team"`, `"joinInstance <id>"`, ...
    public var log: [String] { read { $0.log } }

    // MARK: MeroInstanceBackend

    public func listOrganizations() async throws -> [Organization] {
        try step("listOrganizations") { $0.organizations }
    }

    public func listTeams(orgId: String) async throws -> [Team] {
        try step("listTeams \(orgId)") { $0.teams[orgId] ?? [] }
    }

    public func listInstances(groupId: String) async throws -> [String] {
        try step("listInstances \(groupId)") { Self.instances(in: groupId, $0) }
    }

    public func isMember(instanceId: String) async throws -> Bool {
        try step("isMember \(instanceId)") { $0.members.contains(instanceId) }
    }

    public func joinInstance(instanceId: String) async throws {
        try step("joinInstance \(instanceId)") { _ = $0.members.insert(instanceId) }
    }

    public func foundOrganization(name: String) async throws -> AppFoundedOrganization {
        try step("foundOrganization \(name)") { state in
            guard state.hasRelay else { throw SignedOutError(method: "foundOrganization") }
            let id = Self.mint("aa", &state.next)
            state.organizations.append(
                Organization(id: id, name: name, applicationId: state.applicationId, memberCount: 1))
            state.groupMembers[id] = [AppMember(identity: account, role: GovernanceMemberRole.admin.rawValue)]
            return AppFoundedOrganization(
                orgId: id, haEnabled: state.haEnabled, haError: state.haEnabled ? nil : "not hosted (fake)")
        }
    }

    public func createTeam(orgId: String, name: String, isPublic: Bool) async throws -> String {
        try step("createTeam \(orgId) \(name) \(isPublic ? "open" : "restricted")") { state in
            let id = Self.mint("bb", &state.next)
            state.teams[orgId, default: []].append(Team(groupId: id, name: name, instanceIds: []))
            if isPublic { state.publicTeams.insert(id) }
            state.groupMembers[id] = [AppMember(identity: account, role: GovernanceMemberRole.admin.rawValue)]
            return id
        }
    }

    /// A service's instance (``MeroInstanceBackend/createServiceInstance(groupId:applicationId:service:name:initArgs:)``)
    /// is logged with `applicationId` `package#service`.
    public func createInstance(
        groupId: String, applicationId: String, name: String, initArgs: JSONValue
    ) async throws -> String {
        try step("createInstance \(groupId) \(applicationId) \(name)") { state in
            let id = Self.mint("cc", &state.next)
            var placed = false
            for (organization, list) in state.teams {
                guard let index = list.firstIndex(where: { $0.groupId == groupId }) else { continue }
                let old = list[index]
                state.teams[organization]?[index] = Team(
                    groupId: old.groupId, name: old.name, instanceIds: old.instanceIds + [id])
                placed = true
            }
            if !placed { state.rootInstances[groupId, default: []].append(id) }
            state.members.insert(id)
            state.initArgs[id] = initArgs
            state.instanceNames[id] = name
            return id
        }
    }

    public func createInvitation(orgId: String) async throws -> OrgInvitation {
        try step("createInvitation \(orgId)") { _ in Self.invitation(orgId: orgId) }
    }

    public func joinOrganization(
        orgId: String, invitation: OrgInvitation
    ) async throws -> AppJoinedOrganization {
        try step("joinOrganization \(orgId)") { state in
            if !state.organizations.contains(where: { $0.id == orgId }) {
                state.organizations.append(Organization(id: orgId, name: nil, applicationId: state.applicationId))
            }
            if !(state.groupMembers[orgId] ?? []).contains(where: { $0.identity == account }) {
                state.groupMembers[orgId, default: []].append(
                    AppMember(identity: account, role: GovernanceMemberRole.member.rawValue))
            }
            state.hasRelay = true
            return AppJoinedOrganization(orgId: orgId, published: true, nodeURL: state.joinRelayURL)
        }
    }

    // MARK: Names

    public func listInstanceEntries(groupId: String) async throws -> [AppInstanceEntry] {
        try step("listInstanceEntries \(groupId)") { state in
            Self.instances(in: groupId, state).map { AppInstanceEntry(id: $0, name: state.instanceNames[$0]) }
        }
    }

    /// `nil` for a group this backend does not know.
    public func groupMetadata(groupId: String) async throws -> AppMetadata? {
        try step("groupMetadata \(groupId)") { state in
            guard let name = Self.groupName(groupId, state) else { return nil }
            return AppMetadata(name: name, data: state.groupData[groupId] ?? [:])
        }
    }

    public func instanceMetadata(groupId: String, instanceId: String) async throws -> AppMetadata? {
        try step("instanceMetadata \(groupId) \(instanceId)") { state in
            state.instanceNames[instanceId].map { AppMetadata(name: $0) }
        }
    }

    /// Renames the organization or team in the listings; throws for an unknown group.
    public func setGroupName(groupId: String, name: String) async throws {
        try step("setGroupName \(groupId) \(name)") { state in
            if let index = state.organizations.firstIndex(where: { $0.id == groupId }) {
                let old = state.organizations[index]
                state.organizations[index] = Organization(
                    id: old.id, name: name, applicationId: old.applicationId, memberCount: old.memberCount)
                return
            }
            for (organization, list) in state.teams {
                guard let index = list.firstIndex(where: { $0.groupId == groupId }) else { continue }
                state.teams[organization]?[index] = Team(
                    groupId: groupId, name: name, instanceIds: list[index].instanceIds)
                return
            }
            throw AccountError.invalidInput("no group \(groupId)")
        }
    }

    public func setInstanceName(groupId: String, instanceId: String, name: String) async throws {
        try step("setInstanceName \(groupId) \(instanceId) \(name)") { $0.instanceNames[instanceId] = name }
    }

    // MARK: Leaving and deleting

    /// Drops the organization, its teams and the account's instances in them.
    public func leaveOrganization(orgId: String) async throws {
        try step("leaveOrganization \(orgId)") { state in
            state.organizations.removeAll { $0.id == orgId }
            for team in state.teams[orgId] ?? [] {
                state.members.subtract(team.instanceIds)
                Self.dropMember(account, from: team.groupId, &state)
            }
            state.members.subtract(state.rootInstances[orgId] ?? [])
            state.teams[orgId] = nil
            Self.dropMember(account, from: orgId, &state)
        }
    }

    /// The team stays listed (it may be open); the account is no longer
    /// in it or its instances.
    public func leaveTeam(groupId: String) async throws {
        try step("leaveTeam \(groupId)") { state in
            state.members.subtract(Self.instances(in: groupId, state))
            Self.dropMember(account, from: groupId, &state)
        }
    }

    public func deleteTeam(groupId: String) async throws {
        try step("deleteTeam \(groupId)") { state in
            state.members.subtract(Self.instances(in: groupId, state))
            for organization in state.teams.keys {
                state.teams[organization]?.removeAll { $0.groupId == groupId }
            }
            state.groupMembers[groupId] = nil
            state.publicTeams.remove(groupId)
        }
    }

    public func removeInstance(groupId: String, instanceId: String) async throws {
        try step("removeInstance \(groupId) \(instanceId)") { state in
            for (organization, list) in state.teams {
                guard let index = list.firstIndex(where: { $0.groupId == groupId }) else { continue }
                let old = list[index]
                state.teams[organization]?[index] = Team(
                    groupId: groupId, name: old.name, instanceIds: old.instanceIds.filter { $0 != instanceId })
            }
            state.rootInstances[groupId]?.removeAll { $0 == instanceId }
            state.members.remove(instanceId)
        }
    }

    // MARK: Members

    public func listMembers(groupId: String) async throws -> [AppMember] {
        try step("listMembers \(groupId)") { $0.groupMembers[groupId] ?? [] }
    }

    /// Throws for someone who is not a member.
    public func setMemberRole(groupId: String, identity: String, role: GovernanceMemberRole) async throws {
        try step("setMemberRole \(groupId) \(identity) \(role.rawValue)") { state in
            guard let index = state.groupMembers[groupId]?.firstIndex(where: { $0.identity == identity }),
                let old = state.groupMembers[groupId]?[index]
            else { throw AccountError.invalidInput("\(identity) is not a member of \(groupId)") }
            state.groupMembers[groupId]?[index] = AppMember(identity: identity, role: role.rawValue, name: old.name)
        }
    }

    public func removeMember(groupId: String, identity: String) async throws {
        try step("removeMember \(groupId) \(identity)") { Self.dropMember(identity, from: groupId, &$0) }
    }

    public func setMemberName(groupId: String, name: String) async throws {
        try step("setMemberName \(groupId) \(name)") { state in
            var list = state.groupMembers[groupId] ?? []
            if let index = list.firstIndex(where: { $0.identity == account }) {
                list[index] = AppMember(identity: account, role: list[index].role, name: name)
            } else {
                list.append(AppMember(identity: account, role: GovernanceMemberRole.member.rawValue, name: name))
            }
            state.groupMembers[groupId] = list
        }
    }

    // MARK: Events

    public func events(instanceId: String) -> AsyncThrowingStream<AppInstanceEvent, Error> {
        guard canSubscribe else { return AsyncThrowingStream { $0.finish() } }
        let id = UUID()
        return AsyncThrowingStream { continuation in
            write { $0.streams[id] = (instanceId, continuation) }
            continuation.onTermination = { [weak self] _ in self?.write { $0.streams[id] = nil } }
        }
    }

    // MARK: Driving it

    /// Deliver `event` to every open ``events(instanceId:)`` stream for its instance.
    public func emit(_ event: AppInstanceEvent) {
        let targets = read { $0.streams.values.filter { $0.instanceId == event.instanceId }.map(\.continuation) }
        for continuation in targets { continuation.yield(event) }
    }

    /// Finish every open event stream, with `error` when given.
    public func finishEvents(throwing error: Error? = nil) {
        let targets = read { $0.streams.values.map(\.continuation) }
        for continuation in targets { continuation.finish(throwing: error) }
    }

    /// An invitation to `orgId` shaped like a real one (`inv_…`).
    public static func invitation(orgId: String) -> OrgInvitation {
        OrgInvitation(orgId: orgId, token: "inv_" + String(orgId.prefix(16)))
    }

    // MARK: Plumbing

    private static func mint(_ prefix: String, _ next: inout Int) -> String {
        next += 1
        let digits = String(next, radix: 16)
        return prefix + String(repeating: "0", count: 64 - prefix.count - digits.count) + digits
    }

    private static func instances(in groupId: String, _ state: State) -> [String] {
        for list in state.teams.values {
            if let found = list.first(where: { $0.groupId == groupId }) { return found.instanceIds }
        }
        return state.rootInstances[groupId] ?? []
    }

    private static func groupName(_ groupId: String, _ state: State) -> String?? {
        if let organization = state.organizations.first(where: { $0.id == groupId }) { return .some(organization.name) }
        for list in state.teams.values {
            if let found = list.first(where: { $0.groupId == groupId }) { return .some(found.name) }
        }
        return nil
    }

    private static func dropMember(_ identity: String, from groupId: String, _ state: inout State) {
        state.groupMembers[groupId]?.removeAll { $0.identity == identity }
    }

    private func step<T>(_ entry: String, _ body: (inout State) throws -> T) throws -> T {
        lock.lock()
        defer { lock.unlock() }
        state.log.append(entry)
        if let failure = state.failure { throw failure }
        return try body(&state)
    }

    private func read<T>(_ body: (State) -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body(state)
    }

    private func write(_ body: (inout State) -> Void) {
        lock.lock()
        defer { lock.unlock() }
        body(&state)
    }
}
