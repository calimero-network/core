import MeroKit

// MeroAppSession's names before the glossary's, kept as deprecated aliases.

extension MeroAppSession {
    @available(*, deprecated, message: "use createInvitationLink(orgId:instanceId:)")
    public func createInvitationLink(namespaceId: String, contextId: String? = nil) async throws -> String {
        try await createInvitationLink(orgId: namespaceId, instanceId: contextId)
    }

    @available(*, deprecated, renamed: "didJoinOrganization()")
    public func didJoinNamespace() async { await didJoinOrganization() }
}
