import Foundation

/// The header a relayed answer names the nodes holding what it was about in
/// (comma-separated base URLs), core's `calimero_client::HOLDERS_HEADER`.
let holdersHeader = "x-calimero-holders"

/// Most organizations and apps whose holder is kept; past it, they are all
/// forgotten (core's `MAX_HOLDER_HINTS`).
let maxHolderHints = 1024

/// The holders a relay named, as core's Rust client keeps them: a request
/// about an organization or app goes to the node that holds it, not through
/// a node that relays it, since the relay only adds a hop
/// ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
struct Holders {
    private var known: [String: String] = [:]

    /// The holder known for `subject`.
    func get(_ subject: String) -> String? { known[subject] }

    /// Learn the first holder `header` (the answer's ``holdersHeader``) names
    /// for `subject`; one that is `inUse` (the node the request went to)
    /// forgets it, and an answer that names none leaves what is known.
    mutating func learn(_ subject: String, header: String?, inUse: String) {
        guard let url = Self.named(header) else { return }
        if url == Self.trim(inUse) {
            known[subject] = nil
            return
        }
        if known.count >= maxHolderHints, known[subject] == nil { known.removeAll() }
        known[subject] = url
    }

    /// Send requests about `subject` to the node in use again, until a relay
    /// names its holders anew.
    mutating func forget(_ subject: String) { known[subject] = nil }

    /// What a request is about, as its holder is kept: `org:{org}` for a
    /// route under `orgs/{org}` or a `POST apps` whose `body` names `org`,
    /// `app:{app}` for one under `apps/{app}`. `nil` for any other. `path`
    /// is relative to the node, query included.
    static func subject(method: String, path: String, body: [String: Any]?) -> String? {
        let route = path.drop { $0 == "/" }.split(separator: "?", omittingEmptySubsequences: false).first ?? ""
        let parts = route.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        guard let kind = parts.first else { return nil }
        let id = parts.count > 1 ? parts[1] : nil
        if kind == "orgs", let id, !id.isEmpty { return "org:\(id)" }
        if kind == "apps", let id, !id.isEmpty { return "app:\(id)" }
        if kind == "apps", id == nil, method == "POST", let org = body?["org"] as? String, !org.isEmpty {
            return "org:\(org)"
        }
        return nil
    }

    /// Whether a request may be sent to another node after one failed to
    /// answer it: a read, or a call that carries its idempotency key and no
    /// passkey's approval (`confirm`, whose challenge is single-use).
    static func safeToResend(method: String, body: [String: Any]?) -> Bool {
        if method == "GET" || method == "HEAD" { return true }
        guard let body, body["confirm"] == nil else { return false }
        return body["idempotencyKey"] is String
    }

    /// The first holder `header` names, without a trailing `/`.
    static func named(_ header: String?) -> String? {
        guard let header else { return nil }
        return header.split(separator: ",")
            .map { trim($0.trimmingCharacters(in: .whitespaces)) }
            .first { $0.hasPrefix("https://") || $0.hasPrefix("http://") }
    }

    static func trim(_ url: String) -> String {
        var out = url
        while out.hasSuffix("/") { out.removeLast() }
        return out
    }

    /// `data` as a JSON object, or `nil`.
    static func jsonObject(_ data: Data?) -> [String: Any]? {
        guard let data else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }
}
