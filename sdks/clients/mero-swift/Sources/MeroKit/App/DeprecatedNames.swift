import Foundation

// The app layer's names before the glossary's, kept as deprecated aliases of the current ones.

@available(*, deprecated, renamed: "MeroInstanceBackend")
public typealias MeroAppBackend = MeroInstanceBackend
@available(*, deprecated, renamed: "MeroInstanceBackendUnsupported")
public typealias MeroAppBackendUnsupported = MeroInstanceBackendUnsupported
@available(*, deprecated, renamed: "InstanceContract")
public typealias ContextContract = InstanceContract
@available(*, deprecated, renamed: "CloudInstanceContract")
public typealias CloudContextContract = CloudInstanceContract
@available(*, deprecated, renamed: "SignedOutInstanceContract")
public typealias SignedOutContextContract = SignedOutInstanceContract
@available(*, deprecated, renamed: "BoundInstanceContract")
public typealias BoundContextContract = BoundInstanceContract
@available(*, deprecated, renamed: "InstanceContractCalling")
public typealias ContextContractCalling = InstanceContractCalling
@available(*, deprecated, renamed: "Organization")
public typealias AppNamespace = Organization
@available(*, deprecated, renamed: "Team")
public typealias AppSubgroup = Team
@available(*, deprecated, renamed: "AppFoundedOrganization")
public typealias AppFoundedNamespace = AppFoundedOrganization
@available(*, deprecated, renamed: "AppJoinedOrganization")
public typealias AppJoinedNamespace = AppJoinedOrganization
@available(*, deprecated, renamed: "AppInstanceEntry")
public typealias AppContextEntry = AppInstanceEntry
@available(*, deprecated, renamed: "AppInstanceEvent")
public typealias AppContextEvent = AppInstanceEvent
@available(*, deprecated, renamed: "OrgInvitation")
public typealias SignedGroupOpenInvitation = OrgInvitation

extension OrgCapabilities {
    @available(*, deprecated, renamed: "managePackage")
    public static let manageApplication = OrgCapabilities.managePackage
}

extension OrgInvitation {
    @available(*, deprecated, renamed: "orgId")
    public var namespaceId: String { orgId }
    @available(*, deprecated, renamed: "instanceId")
    public var contextId: String? { instanceId }

    @available(*, deprecated, message: "use init(orgId:token:instanceId:name:)")
    public init(namespaceId: String, token: String, contextId: String? = nil, name: String? = nil) {
        self.init(orgId: namespaceId, token: token, instanceId: contextId, name: name)
    }
}

extension Team {
    @available(*, deprecated, renamed: "instanceIds")
    public var contextIds: [String] { instanceIds }

    @available(*, deprecated, message: "use init(groupId:name:instanceIds:)")
    public init(groupId: String, name: String?, contextIds: [String]) {
        self.init(groupId: groupId, name: name, instanceIds: contextIds)
    }
}

extension AppFoundedOrganization {
    @available(*, deprecated, renamed: "orgId")
    public var namespaceId: String { orgId }

    @available(*, deprecated, message: "use init(orgId:haEnabled:haError:nameError:)")
    public init(namespaceId: String, haEnabled: Bool = true, haError: String? = nil, nameError: String? = nil) {
        self.init(orgId: namespaceId, haEnabled: haEnabled, haError: haError, nameError: nameError)
    }
}

extension AppJoinedOrganization {
    @available(*, deprecated, renamed: "orgId")
    public var namespaceId: String { orgId }

    @available(*, deprecated, message: "use init(orgId:published:nodeURL:)")
    public init(namespaceId: String, published: Bool = true, nodeURL: String) {
        self.init(orgId: namespaceId, published: published, nodeURL: nodeURL)
    }
}

extension AppInstanceEvent {
    @available(*, deprecated, renamed: "instanceId")
    public var contextId: String { instanceId }

    @available(*, deprecated, message: "use init(instanceId:kind:data:id:)")
    public init(contextId: String, kind: String, data: JSONValue? = nil, id: String? = nil) {
        self.init(instanceId: contextId, kind: kind, data: data, id: id)
    }
}

extension BoundInstanceContract {
    @available(*, deprecated, renamed: "instanceId")
    public var contextId: String { instanceId }

    @available(*, deprecated, message: "use init(contract:instanceId:)")
    public init(contract: any InstanceContract, contextId: String) {
        self.init(contract: contract, instanceId: contextId)
    }
}

extension InstanceContract {
    @available(*, deprecated, message: "use query(instanceId:method:args:)")
    public func query(contextId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        try await query(instanceId: contextId, method: method, args: args)
    }
    @available(*, deprecated, message: "use execute(instanceId:method:args:)")
    public func execute(contextId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        try await execute(instanceId: contextId, method: method, args: args)
    }
    @available(*, deprecated, message: "use query(instanceId:method:argsJSON:)")
    public func query(contextId: String, method: String, argsJSON: Data) async throws -> Data {
        try await query(instanceId: contextId, method: method, argsJSON: argsJSON)
    }
    @available(*, deprecated, message: "use execute(instanceId:method:argsJSON:)")
    public func execute(contextId: String, method: String, argsJSON: Data) async throws -> Data {
        try await execute(instanceId: contextId, method: method, argsJSON: argsJSON)
    }
}

extension MeroInstanceBackend {
    @available(*, deprecated, renamed: "listOrganizations()")
    public func listNamespaces() async throws -> [Organization] { try await listOrganizations() }

    @available(*, deprecated, message: "use listTeams(orgId:)")
    public func listSubgroups(namespaceId: String) async throws -> [Team] { try await listTeams(orgId: namespaceId) }

    @available(*, deprecated, message: "use listInstances(groupId:)")
    public func listContexts(groupId: String) async throws -> [String] { try await listInstances(groupId: groupId) }

    @available(*, deprecated, message: "use isMember(instanceId:)")
    public func isMember(contextId: String) async throws -> Bool { try await isMember(instanceId: contextId) }

    @available(*, deprecated, message: "use joinInstance(instanceId:)")
    public func joinContext(contextId: String) async throws { try await joinInstance(instanceId: contextId) }

    @available(*, deprecated, message: "use foundOrganization(name:)")
    public func foundNamespace(name: String) async throws -> AppFoundedOrganization {
        try await foundOrganization(name: name)
    }

    @available(*, deprecated, message: "use createTeam(orgId:name:isPublic:)")
    public func createSubgroup(namespaceId: String, name: String, isPublic: Bool) async throws -> String {
        try await createTeam(orgId: namespaceId, name: name, isPublic: isPublic)
    }

    @available(*, deprecated, message: "use createInstance(groupId:applicationId:name:initArgs:)")
    public func createContext(
        groupId: String, applicationId: String, name: String, initArgs: JSONValue
    ) async throws -> String {
        try await createInstance(groupId: groupId, applicationId: applicationId, name: name, initArgs: initArgs)
    }

    @available(*, deprecated, message: "use createServiceInstance(groupId:applicationId:service:name:initArgs:)")
    public func createServiceContext(
        groupId: String, applicationId: String, service: String, name: String, initArgs: JSONValue
    ) async throws -> String {
        try await createServiceInstance(
            groupId: groupId, applicationId: applicationId, service: service, name: name, initArgs: initArgs)
    }

    @available(*, deprecated, message: "use createInvitation(orgId:)")
    public func createInvitation(namespaceId: String) async throws -> OrgInvitation {
        try await createInvitation(orgId: namespaceId)
    }

    @available(*, deprecated, message: "use joinOrganization(orgId:invitation:)")
    public func joinNamespace(namespaceId: String, invitation: OrgInvitation) async throws -> AppJoinedOrganization {
        try await joinOrganization(orgId: namespaceId, invitation: invitation)
    }

    @available(*, deprecated, message: "use events(instanceId:)")
    public func events(contextId: String) -> AsyncThrowingStream<AppInstanceEvent, Error> {
        events(instanceId: contextId)
    }

    @available(*, deprecated, message: "use listInstanceEntries(groupId:)")
    public func listContextEntries(groupId: String) async throws -> [AppInstanceEntry] {
        try await listInstanceEntries(groupId: groupId)
    }

    @available(*, deprecated, message: "use instanceMetadata(groupId:instanceId:)")
    public func contextMetadata(groupId: String, contextId: String) async throws -> AppMetadata? {
        try await instanceMetadata(groupId: groupId, instanceId: contextId)
    }

    @available(*, deprecated, message: "use setInstanceName(groupId:instanceId:name:)")
    public func setContextName(groupId: String, contextId: String, name: String) async throws {
        try await setInstanceName(groupId: groupId, instanceId: contextId, name: name)
    }

    @available(*, deprecated, message: "use leaveOrganization(orgId:)")
    public func leaveNamespace(namespaceId: String) async throws { try await leaveOrganization(orgId: namespaceId) }

    @available(*, deprecated, renamed: "leaveTeam(groupId:)")
    public func leaveSubgroup(groupId: String) async throws { try await leaveTeam(groupId: groupId) }

    @available(*, deprecated, renamed: "deleteTeam(groupId:)")
    public func deleteSubgroup(groupId: String) async throws { try await deleteTeam(groupId: groupId) }

    @available(*, deprecated, message: "use removeInstance(groupId:instanceId:)")
    public func removeContext(groupId: String, contextId: String) async throws {
        try await removeInstance(groupId: groupId, instanceId: contextId)
    }
}
