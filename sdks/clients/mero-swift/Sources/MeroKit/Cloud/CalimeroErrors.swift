import Foundation

// What a Calimero 1.0 node's refusals mean to a caller. Port of mero-js
// `cloud-v2/errors.ts`.
//
// The node answers an error as `{ error: CODE, message, details }` with an
// HTTP status. ``errorFrom(status:body:retryAfter:)`` is the one place the
// client turns that into an error a caller can switch on; every call, view
// and event stream goes through it. It matches the status and the code
// together, never the status alone. Anything it does not recognise stays a
// plain ``CalimeroError`` carrying both.
//
// Every typed error is a subclass of ``CalimeroError``, so
// `catch let error as CalimeroError` and its `status` and `code` keep working
// for all of them, and `catch let error as AppError` picks out one.

/// A refusal the node answered. (== mero-js `CalimeroError`.)
public class CalimeroError: Error, LocalizedError, CustomStringConvertible, @unchecked Sendable {
    /// The HTTP status.
    public let status: Int
    /// The node's code (`NOT_FOUND`, `APP_ERROR`, …).
    public let code: String
    /// The node's message.
    public let message: String
    /// The node's `details`.
    public let details: [String: JSONValue]

    public init(status: Int, code: String, message: String, details: [String: JSONValue] = [:]) {
        self.status = status
        self.code = code
        self.message = message
        self.details = details
    }

    public var errorDescription: String? { "\(status) \(code): \(message)" }
    public var description: String { errorDescription ?? code }
}

/// `401 UNAUTHENTICATED` that refreshing could not answer: sign in (again)
/// and repeat the request. The client refreshes once by itself when it holds
/// a refresh token; this reaches a caller when there is none (an API key) or
/// the refresh was refused. (== mero-js `LoginRequired`.)
public final class LoginRequired: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 401, code: "UNAUTHENTICATED", message: message, details: details)
    }
}

/// `401 PASSKEY_UNKNOWN_HERE`: a sign-in (or a confirmation) with a passkey
/// no account of this cluster has: one made on another cluster that shares
/// the rp-id (every Calimero Cloud cluster uses `calimero.network`), or one
/// removed from its account. Not a ``LoginRequired``: the client does not
/// refresh for it, and signing in again with the same passkey fails the same
/// way. Offer to sign up here, or send the person to their own cluster.
/// (== mero-js `PasskeyUnknownHere`.)
public final class PasskeyUnknownHere: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(
            status: 401, code: "PASSKEY_UNKNOWN_HERE",
            message: message.isEmpty
                ? "this passkey belongs to another Calimero cluster or was removed from this one" : message,
            details: details)
    }
}

/// A passkey held to another site
/// ([Registered origins](https://calimero-network.github.io/core/protocol/identities/#registered-origins)):
/// a passkey made on an app's page (a deployment's host, a package's host or
/// a registered domain) opens that site alone, so the cluster refuses it
/// anywhere else. The node answers it `401 UNAUTHENTICATED` "this passkey was
/// registered for another site" at a sign-in, and `403 ASSERTION_REFUSED` at a
/// confirmation; `status` and `code` keep which.
///
/// Not a ``LoginRequired``: neither a refresh nor the same passkey again
/// helps, so the client never retries it. Keep every step of a flow on the
/// site the passkey was made on; a page that needs another site needs a
/// passkey made there. (== mero-js `PasskeySiteRefused`.)
public final class PasskeySiteRefused: CalimeroError, @unchecked Sendable {
    override public init(status: Int, code: String, message: String, details: [String: JSONValue] = [:]) {
        super.init(
            status: status, code: code,
            message: message.isEmpty ? "this passkey was registered for another site" : message, details: details)
    }
}

/// `403 ADMISSION_REQUIRED`: the deployment the sign-up came through takes
/// new accounts only with an admission from a gate it trusts (a captcha, an
/// email code), bound to the new passkey; no account was made. Run the gate's
/// step, then finish the sign-up again with its `admission`. `details` is the
/// node's, as it sent them (which gate, say). (== mero-js `AdmissionRequired`.)
public final class AdmissionRequired: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(
            status: 403, code: "ADMISSION_REQUIRED",
            message: message.isEmpty ? "this sign-up needs an admission from the deployment's gate" : message,
            details: details)
    }
}

/// `409 INSTANCES_FULL`: the deployment holds as many instances as it may
/// (its cap, or its rate per minute); nothing was created, no organization
/// either. Tell the person to try again later. (== mero-js `InstancesFull`.)
public final class InstancesFull: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(
            status: 409, code: "INSTANCES_FULL",
            message: message.isEmpty ? "this deployment takes no more instances now" : message, details: details)
    }
}

/// `421 WRONG_NODE`: this node runs a mero-tee release the account's owners
/// have not approved, so it neither issues nor takes the account's sessions.
/// The client moves to the next node it was given (`nodes`) and repeats the
/// request once by itself; this reaches a caller when it knows no other node,
/// when the next one refused too, or after a sign-in (which needs the passkey
/// again: repeat it, and it goes to the next node). (== mero-js `WrongNode`.)
public final class WrongNode: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 421, code: "WRONG_NODE", message: message, details: details)
    }
}

/// `421 NOT_LEADER`: the request must run on the leader, which
/// `details.leaderUrl` names. The client repeats the request once there when
/// the leader is one of the nodes it was given (and so attests under the same
/// policy); otherwise this reaches the caller. mero-js maps this to a plain
/// `CalimeroError`; the type is an addition, a `CalimeroError` all the same.
public final class NotLeader: CalimeroError, @unchecked Sendable {
    /// The leader's URL, when the node named it.
    public let leaderUrl: String?

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        leaderUrl = details["leaderUrl"]?.stringValue
        super.init(status: 421, code: "NOT_LEADER", message: message, details: details)
    }
}

/// `404 NOT_FOUND`: what the request names does not exist for this caller.
/// For an app this does not say whether it exists: an account the app does
/// not admit gets the same answer. (== mero-js `NotFound`.)
public final class NotFound: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 404, code: "NOT_FOUND", message: message, details: details)
    }
}

/// `412 CONFIRM_REQUIRED`: the call needs the account holder's passkey over a
/// challenge in `details`. The `*Confirmed` methods answer it themselves; it
/// reaches a caller only from a method that was given no passkey.
/// (== mero-js `ConfirmRequired`.)
public final class ConfirmRequired: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 412, code: "CONFIRM_REQUIRED", message: message, details: details)
    }
}

/// `428 OPERATOR_SIGNATURE_REQUIRED`: an operator decision needs the
/// operator key's signature over the statement in `details` (`subject`,
/// `method`, `args`, `nonce`, `cluster`, and its exact bytes, `message`,
/// base64). The client answers it with an ``OperatorSigner``
/// (``CalimeroClient/useOperatorSigner(_:)``); it reaches a caller without one.
public final class OperatorSignatureRequired: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 428, code: "OPERATOR_SIGNATURE_REQUIRED", message: message, details: details)
    }
}

/// The user declined the passkey prompt a confirmation asked for. Nothing was
/// sent. Not a node refusal, so not a ``CalimeroError``. (== mero-js `ConfirmCancelled`.)
public struct ConfirmCancelled: Error, LocalizedError, Sendable {
    public let cause: String?

    public init(cause: String? = nil) {
        self.cause = cause
    }

    public var errorDescription: String? { "the passkey confirmation was cancelled" }
}

/// `413 ARGS_TOO_LARGE`: the call's arguments are over the node's limit; it
/// did not run. (== mero-js `ArgsTooLarge`.)
public final class ArgsTooLarge: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 413, code: "ARGS_TOO_LARGE", message: message, details: details)
    }
}

/// `409 IDEMPOTENCY_MISMATCH`: the idempotency key was used before with
/// different arguments. (== mero-js `IdempotencyMismatch`.)
public final class IdempotencyMismatch: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 409, code: "IDEMPOTENCY_MISMATCH", message: message, details: details)
    }
}

/// `409 RELEASE_DEADLINE`: a mero-tee release's deadline has passed and the
/// set that governs this work has not approved it or a newer one, so new work
/// is refused. Approving ``release`` lifts it. (== mero-js `ReleaseDeadlineError`.)
public final class ReleaseDeadlineError: CalimeroError, @unchecked Sendable {
    /// The release to approve.
    public let release: String
    /// Its deadline, RFC 3339 (`""` when the node did not say).
    public let after: String

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        release = details["release"]?.stringValue ?? ""
        after = details["after"]?.stringValue ?? ""
        super.init(status: 409, code: "RELEASE_DEADLINE", message: message, details: details)
    }
}

/// `409 CONSENT_STALE`: what a consent page showed changed before the person
/// approved. Nothing was approved; ask for a new consent request.
/// (== mero-js `ConsentStale`.)
public final class ConsentStale: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 409, code: "CONSENT_STALE", message: message, details: details)
    }
}

/// `403 ORIGIN_NOT_REGISTERED` (core rc.9+): a sign-up or sign-in named a web
/// origin the cluster does not know, neither one of its own nor one a
/// package's manager registered (``CalimeroClient/addPackageOrigin(_:origin:passkey:rpId:)``).
/// ``origin`` is the origin the ceremony named and ``package`` the package it
/// was expected for, when known. (== mero-js `OriginNotRegistered`.)
public final class OriginNotRegistered: CalimeroError, @unchecked Sendable {
    public let origin: String
    public let package: String

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        origin = details["origin"]?.stringValue ?? ""
        package = details["package"]?.stringValue ?? ""
        super.init(status: 403, code: "ORIGIN_NOT_REGISTERED", message: message, details: details)
    }
}

/// `400 BAD_ORIGIN` or `400 BAD_RP_ID`: the origin a package's manager tried
/// to register is not a bare web origin (`scheme://host[:port]`), or the
/// relying-party id given for it does not fit its host. `code` says which.
/// (== mero-js `BadOrigin`.)
public final class BadOrigin: CalimeroError, @unchecked Sendable {
    public init(code: String, message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 400, code: code, message: message, details: details)
    }
}

/// `409 ORIGIN_TAKEN`: the origin is registered already (for this package or
/// another), or it is one of the cluster's own. (== mero-js `OriginTaken`.)
public final class OriginTaken: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 409, code: "ORIGIN_TAKEN", message: message, details: details)
    }
}

/// `409 RUNTIME_TOO_OLD`: a node that would run the app runs an older
/// runtime than the release's signed `minRuntimeVersion`. Nothing ran.
/// (== mero-js `RuntimeTooOld`.)
public final class RuntimeTooOld: CalimeroError, @unchecked Sendable {
    /// The runtime the release needs.
    public let minRuntimeVersion: String
    /// Each node that falls short, and what it runs, as the node said it.
    public let nodes: [JSONValue]

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        minRuntimeVersion = details["minRuntimeVersion"]?.stringValue ?? ""
        nodes = details["nodes"]?.arrayValue ?? []
        super.init(status: 409, code: "RUNTIME_TOO_OLD", message: message, details: details)
    }
}

/// `400 NOT_SERVING`: a served origin (`served: true`) was asked of a
/// cluster that serves no frontends. (== mero-js `NotServing`.)
public final class NotServing: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 400, code: "NOT_SERVING", message: message, details: details)
    }
}

/// `409 CLUSTER_NOT_UPGRADED`: the change needs every node of the cluster on
/// the node's release or later, and one is not yet. Retry once the cluster
/// is upgraded. (== mero-js `ClusterNotUpgraded`.)
public final class ClusterNotUpgraded: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 409, code: "CLUSTER_NOT_UPGRADED", message: message, details: details)
    }
}

/// `409 FEATURE_NOT_ACTIVE`: the command (or a field of it) needs a cluster
/// version not every node supports yet, during a rollout; nothing was done.
/// ``feature`` names it, ``needs`` is the core release it needs and
/// ``active`` the cluster's version now (`""` when unknown).
/// (== mero-js `FeatureNotActive`.)
public final class FeatureNotActive: CalimeroError, @unchecked Sendable {
    public let feature: String
    public let needs: String
    public let active: String

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        feature = details["feature"]?.stringValue ?? ""
        needs = details["needs"]?.stringValue ?? ""
        active = details["active"]?.stringValue ?? ""
        super.init(status: 409, code: "FEATURE_NOT_ACTIVE", message: message, details: details)
    }
}

/// `429 QUOTA_EXCEEDED`: the caller holds as many of something (origins,
/// blobs, an organization's file bytes, …) as it may. (== mero-js `QuotaExceeded`.)
public final class QuotaExceeded: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(status: 429, code: "QUOTA_EXCEEDED", message: message, details: details)
    }
}

/// A `429` that carries `Retry-After`: the node asks the caller to wait that
/// many seconds, which ``CalimeroClient/callWithBody(app:method:args:data:idempotencyKey:)``
/// and ``CalimeroClient/viewStream(app:method:args:minIndex:)`` do, up to a bound.
public final class RateLimited: CalimeroError, @unchecked Sendable {
    /// Seconds the node asked to wait.
    public let retryAfter: Double

    public init(code: String, message: String, details: [String: JSONValue] = [:], retryAfter: Double) {
        self.retryAfter = retryAfter
        super.init(status: 429, code: code, message: message, details: details)
    }
}

/// The recovery code is not one the cluster holds: mistyped, replaced by a
/// newer one, or spent by a recovery that started. The node answers it
/// `401`; a recovery is signed out, so it is this error, not
/// ``LoginRequired``. (== mero-js `WrongRecoveryCode`.)
public final class WrongRecoveryCode: CalimeroError, @unchecked Sendable {
    public init(_ message: String, details: [String: JSONValue] = [:]) {
        super.init(
            status: 401, code: "UNAUTHENTICATED", message: message.isEmpty ? "unknown or used recovery code" : message,
            details: details)
    }
}

/// Why a sign-up was refused (``SignUpRefused/reason``), read from what the
/// node said. (== mero-js `SignUpRefusal`.)
public enum SignUpRefusal: String, Sendable, Equatable {
    /// The cluster takes new accounts with an invite only.
    case inviteOnly = "invite-only"
    /// Only a cluster sign-up invite (the operator's or the owner's) admits.
    case closed
    /// The invite is not one the cluster knows (mistyped, revoked, used up).
    case unknownInvite = "unknown-invite"
    /// Past its expiry, or no use left.
    case expiredInvite = "expired-invite"
    /// The organization the invite was for was deleted.
    case orgGone = "org-gone"
    case other
}

/// `403 SIGN_UP_REFUSED` (core rc.9+): the cluster's sign-up policy does not
/// take this sign-up (``CalimeroClient/signUpPolicy()``), answered by
/// `register/begin` before a passkey is made and by `register/finish` before
/// its challenge is spent. (== mero-js `SignUpRefused`.)
public final class SignUpRefused: CalimeroError, @unchecked Sendable {
    public let reason: SignUpRefusal

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        reason = Self.refusal(message)
        super.init(status: 403, code: "SIGN_UP_REFUSED", message: message, details: details)
    }

    private static func refusal(_ message: String) -> SignUpRefusal {
        if message.contains("invite only") { return .inviteOnly }
        if message.contains("pre-authorized") || message.contains("sign-up invite") { return .closed }
        if message.contains("unknown invite") { return .unknownInvite }
        if message.contains("invite has expired") { return .expiredInvite }
        if message.contains("organization is gone") { return .orgGone }
        return .other
    }
}

/// `409 RECOVERY_NOT_READY` (core rc.9+): an organization's recovery may
/// finish only once its 72-hour delay has passed. ``readyAt`` is when it may
/// (Unix seconds), when the node said. (== mero-js `RecoveryNotReady`.)
public final class RecoveryNotReady: CalimeroError, @unchecked Sendable {
    public let readyAt: Int?

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        readyAt = details["readyAt"]?.doubleValue.map { Int($0) }
        super.init(status: 409, code: "RECOVERY_NOT_READY", message: message, details: details)
    }
}

/// `422 APP_ERROR`: the app refused the call. ``appCode`` is the app's
/// declared error (`Taken`, `Forbidden`, …) and ``fields`` its named fields.
/// The call was logged, so its idempotency key is spent. (== mero-js `AppError`.)
public final class AppError: CalimeroError, @unchecked Sendable {
    public let appCode: String
    public let fields: [String: JSONValue]

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        // The node puts the app's error in `details` as `{ code, fields }`; an
        // older node nests it under `details.error`. Positional payloads
        // (`"0"`, `"1"`) are never read as fields.
        let source: [String: JSONValue] =
            details["code"]?.stringValue != nil ? details : (details["error"]?.objectValue ?? [:])
        appCode = source["code"]?.stringValue ?? ""
        fields = source["fields"]?.objectValue ?? [:]
        super.init(status: 422, code: "APP_ERROR", message: message, details: details)
    }
}

/// `422 TRAP`: the run trapped (`OutOfFuel`, `OutOfMemory`, …). The call was
/// logged. (== mero-js `TrapError`.)
public final class TrapError: CalimeroError, @unchecked Sendable {
    public let kind: String

    public init(_ message: String, details: [String: JSONValue] = [:]) {
        kind = details["kind"]?.stringValue ?? ""
        super.init(status: 422, code: "TRAP", message: message, details: details)
    }
}

/// Whether a call the node answered 503 may have committed: `.no` when the
/// node says it did not (`TIMEOUT`, `MIGRATING`), `.unknown` otherwise. Never
/// a plain boolean: "unknown" must not read as "no". (== mero-js `Committed`.)
public enum Committed: String, Sendable, Equatable {
    case no
    case unknown
}

/// Any `503`, or a connection that failed, after the client's retries with
/// the same idempotency key ran out. ``reason`` is the node's code in lower
/// case (`timeout`, `migrating`, `unavailable`, …), or `network` when the node
/// gave no answer at all (code `NETWORK`); such a call may have committed.
/// (== mero-js `UnavailableError`.)
public final class UnavailableError: CalimeroError, @unchecked Sendable {
    public let reason: String
    public let committed: Committed
    /// Seconds the node asked to wait, when it said.
    public let retryAfter: Double?
    /// What failed, when the node gave no answer.
    public let cause: Error?

    public init(
        code: String, message: String, details: [String: JSONValue] = [:], retryAfter: Double? = nil,
        cause: Error? = nil
    ) {
        reason = code.lowercased()
        committed = code == "TIMEOUT" || code == "MIGRATING" ? .no : .unknown
        self.retryAfter = retryAfter
        self.cause = cause
        super.init(status: 503, code: code, message: message, details: details)
    }
}

/// What the node says when a passkey is held to another site (core `api.rs`, `check_assertion_for`).
private let anotherSite = "registered for another site"

/// The error for a refusal the node answered with `status` and `body` (its
/// JSON `{ error, message, details }`, or whatever it sent). The one place
/// statuses become typed errors. (== mero-js `errorFrom`.)
public func errorFrom(status: Int, body: JSONValue?, retryAfter header: String? = nil) -> CalimeroError {
    let value = body?.objectValue ?? [:]
    let code = value["error"]?.stringValue ?? "ERROR"
    let message = value["message"]?.stringValue ?? ""
    let details = value["details"]?.objectValue ?? [:]
    let retryAfter = [
        details["retryAfter"]?.doubleValue, header.flatMap { Double($0.trimmingCharacters(in: .whitespaces)) },
    ]
    .lazy.compactMap { $0 }.first { $0.isFinite && $0 >= 0 }
    if status == 503 {
        return UnavailableError(code: code, message: message, details: details, retryAfter: retryAfter)
    }
    switch "\(status) \(code)" {
    case "401 UNAUTHENTICATED":
        // A passkey held to another site: no refresh answers it.
        if message.contains(anotherSite) {
            return PasskeySiteRefused(status: status, code: code, message: message, details: details)
        }
        return LoginRequired(message, details: details)
    case "403 ASSERTION_REFUSED":
        // A confirmation's passkey refused; only the site's refusal is typed.
        if message.contains(anotherSite) {
            return PasskeySiteRefused(status: status, code: code, message: message, details: details)
        }
        return CalimeroError(status: status, code: code, message: message, details: details)
    case "401 PASSKEY_UNKNOWN_HERE": return PasskeyUnknownHere(message, details: details)
    case "421 WRONG_NODE": return WrongNode(message, details: details)
    case "421 NOT_LEADER": return NotLeader(message, details: details)
    case "404 NOT_FOUND": return NotFound(message, details: details)
    case "409 IDEMPOTENCY_MISMATCH": return IdempotencyMismatch(message, details: details)
    case "409 RELEASE_DEADLINE": return ReleaseDeadlineError(message, details: details)
    case "409 CONSENT_STALE": return ConsentStale(message, details: details)
    case "412 CONFIRM_REQUIRED": return ConfirmRequired(message, details: details)
    case "428 OPERATOR_SIGNATURE_REQUIRED": return OperatorSignatureRequired(message, details: details)
    case "413 ARGS_TOO_LARGE": return ArgsTooLarge(message, details: details)
    case "422 APP_ERROR": return AppError(message, details: details)
    case "422 TRAP": return TrapError(message, details: details)
    default:
        if let error = accountError(status: status, code: code, message: message, details: details) { return error }
        if status == 429, let retryAfter {
            return RateLimited(code: code, message: message, details: details, retryAfter: retryAfter)
        }
        return CalimeroError(status: status, code: code, message: message, details: details)
    }
}

/// The sign-up, origin, quota, recovery and rollout refusals, apart so
/// ``errorFrom(status:body:retryAfter:)`` stays one readable switch.
private func accountError(
    status: Int, code: String, message: String, details: [String: JSONValue]
) -> CalimeroError? {
    switch "\(status) \(code)" {
    case "403 SIGN_UP_REFUSED": return SignUpRefused(message, details: details)
    case "403 ORIGIN_NOT_REGISTERED": return OriginNotRegistered(message, details: details)
    case "400 BAD_ORIGIN", "400 BAD_RP_ID": return BadOrigin(code: code, message: message, details: details)
    case "409 ORIGIN_TAKEN": return OriginTaken(message, details: details)
    case "429 QUOTA_EXCEEDED": return QuotaExceeded(message, details: details)
    case "409 RECOVERY_NOT_READY": return RecoveryNotReady(message, details: details)
    case "409 RUNTIME_TOO_OLD": return RuntimeTooOld(message, details: details)
    case "400 NOT_SERVING": return NotServing(message, details: details)
    case "409 CLUSTER_NOT_UPGRADED": return ClusterNotUpgraded(message, details: details)
    case "409 FEATURE_NOT_ACTIVE": return FeatureNotActive(message, details: details)
    case "403 ADMISSION_REQUIRED": return AdmissionRequired(message, details: details)
    case "409 INSTANCES_FULL": return InstancesFull(message, details: details)
    default: return nil
    }
}

/// ``errorFrom(status:body:retryAfter:)`` for a raw body: JSON when it is,
/// else its text as the message.
public func errorFrom(status: Int, data: Data, retryAfter: String? = nil) -> CalimeroError {
    if data.isEmpty { return errorFrom(status: status, body: .object([:]), retryAfter: retryAfter) }
    if let json = try? MeroJSON.decode(JSONValue.self, from: data) {
        return errorFrom(status: status, body: json, retryAfter: retryAfter)
    }
    return errorFrom(
        status: status, body: .object(["message": .string(String(decoding: data, as: UTF8.self))]),
        retryAfter: retryAfter)
}
