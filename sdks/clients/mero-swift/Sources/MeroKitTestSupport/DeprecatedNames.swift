import MeroKit

// The test support's names before the glossary's, kept as deprecated aliases.

@available(*, deprecated, renamed: "RecordingInstanceContract")
public typealias RecordingContextContract = RecordingInstanceContract

extension RecordedContractCall {
    @available(*, deprecated, renamed: "instanceId")
    public var contextId: String { instanceId }
}

extension InMemoryAppBackend {
    @available(*, deprecated, renamed: "organizations")
    public var namespaces: [Organization] {
        get { organizations }
        set { organizations = newValue }
    }
    @available(*, deprecated, renamed: "teams")
    public var subgroups: [String: [Team]] {
        get { teams }
        set { teams = newValue }
    }
    @available(*, deprecated, renamed: "rootInstances")
    public var rootContexts: [String: [String]] {
        get { rootInstances }
        set { rootInstances = newValue }
    }
    @available(*, deprecated, renamed: "publicTeams")
    public var publicSubgroups: Set<String> { publicTeams }
    @available(*, deprecated, renamed: "instanceNames")
    public var contextNames: [String: String] {
        get { instanceNames }
        set { instanceNames = newValue }
    }

    @available(*, deprecated, message: "use invitation(orgId:)")
    public static func invitation(namespaceId: String) -> OrgInvitation { invitation(orgId: namespaceId) }
}
