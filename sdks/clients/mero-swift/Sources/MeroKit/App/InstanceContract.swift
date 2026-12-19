import Foundation

// An app instance's contract, as an app on a phone reaches it. In Calimero
// 1.0 a read is a view (`POST /apps/{app}/views`) and a write an intent
// (`POST /apps/{app}/intents`), sealed to an attested node. Every app makes
// the same two calls; only the method names differ, and those belong to the
// app (or to the client mero-devtools-js generates for it, over
// ``InstanceContractCalling``). A "instance" here is an app instance: its id is
// the instance's app id (the node also takes its instance id,
// `SHA-256(app_id)` hex).

/// The two ways an app reaches the contract in an instance.
/// (== Kotlin `com.calimero.mero.app.InstanceContract`.)
///
/// ``CloudInstanceContract`` is the real one; ``SignedOutInstanceContract``
/// stands in while signed out. ``bound(to:)`` fixes the instance, for
/// a generated client.
public protocol InstanceContract: Sendable {
    /// Run a view (`#[app::view]`) as the account: `POST /apps/{app}/views`.
    func query(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue?
    /// Run a mutation as the account: `POST /apps/{app}/intents`.
    func execute(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue?

    /// ``query(instanceId:method:args:)`` with JSON bytes in and out, every
    /// number kept as written: what ``BoundInstanceContract`` calls. `argsJSON`
    /// is canonical JSON; the result is the return value (`null` for none).
    func query(instanceId: String, method: String, argsJSON: Data) async throws -> Data
    /// ``execute(instanceId:method:args:)`` with JSON bytes in and out, as
    /// ``query(instanceId:method:argsJSON:)``.
    func execute(instanceId: String, method: String, argsJSON: Data) async throws -> Data
}

extension InstanceContract {
    /// This contract with `instanceId` fixed: what a generated client calls.
    public func bound(to instanceId: String) -> BoundInstanceContract {
        BoundInstanceContract(contract: self, instanceId: instanceId)
    }

    /// Through ``query(instanceId:method:args:)``, so through ``JSONValue``:
    /// an integer beyond 2^53 loses digits. ``CloudInstanceContract`` keeps
    /// them; a contract of your own should implement this to keep them too.
    public func query(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        let result = try await query(instanceId: instanceId, method: method, args: try Self.jsonValue(argsJSON))
        return CanonicalJSON.data(result ?? .null)
    }

    /// Through ``execute(instanceId:method:args:)``, as ``query(instanceId:method:argsJSON:)``.
    public func execute(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        let result = try await execute(instanceId: instanceId, method: method, args: try Self.jsonValue(argsJSON))
        return CanonicalJSON.data(result ?? .null)
    }

    static func jsonValue(_ data: Data) throws -> JSONValue {
        do {
            return try JSONDecoder().decode(JSONValue.self, from: data)
        } catch {
            throw AccountError.invalidInput("argsJSON is not JSON: \(error.localizedDescription)")
        }
    }
}

/// ``InstanceContract`` over a ``CalimeroClient``. (== Kotlin `CloudInstanceContract`.)
///
/// - `query` is ``CalimeroClient/view(_:_:_:stale:minIndex:)`` (strong);
///   the method's return value is the view's `result`.
/// - `execute` is ``CalimeroClient/call(_:_:_:idempotencyKey:)``: an intent,
///   retried on a 503 with one idempotency key; the method's return value is
///   the call's `result`. An app's refusal throws ``AppError``.
///
/// The byte-level calls keep every number exactly as written, both ways.
public struct CloudInstanceContract: InstanceContract {
    public let client: CalimeroClient

    public init(client: CalimeroClient) {
        self.client = client
    }

    public func query(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        let result = try await client.view(instanceId, method, args).result
        return result == .null ? nil : result
    }

    public func execute(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        let result = try await client.call(instanceId, method, args).result
        return result == .null ? nil : result
    }

    public func query(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        try Self.result(try await client.viewJSON(instanceId, method, argsJSON: argsJSON))
    }

    public func execute(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        try Self.result(try await client.callJSON(instanceId, method, argsJSON: argsJSON))
    }

    /// The `result` of an answer, byte for byte (`null` when absent).
    static func result(_ answer: Data) throws -> Data {
        let node: LiteralJSON.Node
        do {
            node = try LiteralJSON.parse(answer)
        } catch {
            throw AccountError.protocolViolation("the node's answer is not JSON")
        }
        return Data(LiteralJSON.write(node["result"] ?? .null).utf8)
    }
}

/// No one is signed in: there is no account to call the contract as.
/// (== Kotlin `SignedOutException`; 0.x: `AccountError.noRelay`.)
public struct SignedOutError: Error, LocalizedError, Equatable, Sendable {
    /// The method that was called.
    public let method: String

    public init(method: String) {
        self.method = method
    }

    public var errorDescription: String? { "\(method) needs a signed-in account" }
}

/// The contract while no one is signed in: every call throws
/// ``SignedOutError``, naming the method. (== Kotlin `SignedOutInstanceContract`.)
public struct SignedOutInstanceContract: InstanceContract {
    public init() {}

    public func query(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        throw SignedOutError(method: method)
    }

    public func execute(instanceId: String, method: String, args: JSONValue) async throws -> JSONValue? {
        throw SignedOutError(method: method)
    }

    public func query(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        throw SignedOutError(method: method)
    }

    public func execute(instanceId: String, method: String, argsJSON: Data) async throws -> Data {
        throw SignedOutError(method: method)
    }
}

/// One instance's contract, in the shape a generated client calls: JSON in,
/// JSON out, as UTF-8 bytes. (== Kotlin `InstanceContractCalling`, which takes
/// and returns strings.)
///
/// ``BoundInstanceContract`` is the SDK's; ``InstanceContract/bound(to:)`` makes one.
public protocol InstanceContractCalling: Sendable {
    /// Run a view: `argsJSON` is the argument object; the result is the
    /// method's return value as JSON (`null` when it returns nothing).
    func query(method: String, argsJSON: Data) async throws -> Data
    /// Run a mutation: as ``query(method:argsJSON:)``, as an intent.
    func execute(method: String, argsJSON: Data) async throws -> Data
}

/// A ``InstanceContract`` with its instance fixed. (== Kotlin `BoundInstanceContract`.)
///
/// JSON passes through as text, never as a ``JSONValue``: an integer beyond
/// 2^53 (a `u64` nanosecond timestamp, `u64::MAX`) reaches the contract and
/// comes back exactly as written. The arguments are checked and put in
/// canonical spelling (keys sorted, no whitespace) before the call; empty
/// `argsJSON` is `{}`, and anything that is not JSON is refused
/// (``AccountError/invalidInput(_:)``) before a request is made.
public struct BoundInstanceContract: InstanceContractCalling {
    public let contract: any InstanceContract
    public let instanceId: String

    public init(contract: any InstanceContract, instanceId: String) {
        self.contract = contract
        self.instanceId = instanceId
    }

    public func query(method: String, argsJSON: Data) async throws -> Data {
        try await contract.query(instanceId: instanceId, method: method, argsJSON: try Self.args(argsJSON))
    }

    public func execute(method: String, argsJSON: Data) async throws -> Data {
        try await contract.execute(instanceId: instanceId, method: method, argsJSON: try Self.args(argsJSON))
    }

    /// `data` in canonical spelling, `{}` when empty.
    static func args(_ data: Data) throws -> Data {
        if data.allSatisfy({ $0 == 0x20 || $0 == 0x0A || $0 == 0x0D || $0 == 0x09 }) { return Data("{}".utf8) }
        do {
            return try LiteralJSON.canonical(data)
        } catch {
            throw AccountError.invalidInput("argsJSON is not JSON: \(error)")
        }
    }
}
