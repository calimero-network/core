import Foundation
import MeroKit

// `GET /orgs/{org}` answers an organization's members a page at a time: each
// page holds a slice of `members`, `capabilities`, `memberMetadata` and
// `allApps` (the caller on every page), and the teams and settings whole.
// (== mero-react's `useOrg`.)

/// Every page of `GET /orgs/{org}` as one answer, read through `get` (the
/// cursor, `nil` for the first page); a cursor the node repeats is an error,
/// as ``allPages(_:)``'s is.
func wholeOrg(_ get: (String?) async throws -> JSONValue) async throws -> JSONValue {
    let pages = try await allPages { page in
        let answer = try await get(page.cursor)
        return (items: [answer], next: answer["next"]?.stringValue)
    }
    return mergedOrgPages(pages)
}

/// The pages of one `GET /orgs/{org}` as one answer: the first page, with the
/// members, capabilities, member metadata and apps of every later page added,
/// and no `next`.
func mergedOrgPages(_ pages: [JSONValue]) -> JSONValue {
    guard var org = pages.first?.objectValue else { return pages.first ?? .null }
    for page in pages.dropFirst() {
        for field in ["members", "capabilities", "memberMetadata"] {
            guard let more = page[field]?.objectValue else { continue }
            var merged = org[field]?.objectValue ?? [:]
            merged.merge(more) { _, later in later }
            org[field] = .object(merged)
        }
        if let more = page["allApps"]?.arrayValue {
            var apps = org["allApps"]?.arrayValue ?? []
            for app in more where !apps.contains(app) {
                apps.append(app)
            }
            org["allApps"] = .array(apps)
        }
    }
    org["next"] = .null
    return .object(org)
}
