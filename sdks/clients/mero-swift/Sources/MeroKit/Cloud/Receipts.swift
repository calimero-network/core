import CryptoKit
import Foundation

#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

// Checking a pipeline run's receipt as core's `calimero-client` does
// (`Client::verify_app_cluster`, `attest::verify_receipt_key`,
// `Client::verify_receipt`): the receipt is signed by the answering node's
// receipt key, and that key is one every replica's quote attests, bound to the
// cluster and node the entry node names. A quote of the unbound
// `receipt-key.v2` form is never accepted. A version 2 receipt also proves
// each job's report: its job key signed what the proof says, and a job node's
// quote under the client's policy binds that key, node, cluster and cluster
// identity. Port of mero-js `client/receipts.ts`.

/// A receipt, or an attestation it rests on, that does not check out.
/// (mero-js throws a plain `Error` with the same messages.)
public struct ReceiptError: Error, LocalizedError, Sendable, Equatable, CustomStringConvertible {
    public let message: String

    public init(_ message: String) { self.message = message }

    public var errorDescription: String? { message }
    public var description: String { message }
}

/// A file named by id, size and plaintext SHA-256 (hex). (== mero-js `FileRef`.)
public struct ReceiptFileRef: Codable, Sendable, Equatable, Hashable {
    public var id: String
    public var size: UInt64
    public var sha256: String
}

/// A run's resource use, as decimal strings. (== mero-js `StepRunProof.usage`.)
public struct ReceiptUsage: Codable, Sendable, Equatable {
    public var cpuMicros: String
    public var gibMicros: String
    public var fuel: String
}

/// A file as a job's report signs it: id, plaintext size and SHA-256, and
/// each ciphertext segment's SHA-256 (lowercase hex). (== mero-js `JobOutput`.)
public struct JobOutput: Codable, Sendable, Equatable {
    public var id: String
    public var size: UInt64
    public var sha256: String
    public var segments: [String]

    public init(id: String, size: UInt64, sha256: String, segments: [String]) {
        self.id = id
        self.size = size
        self.sha256 = sha256
        self.segments = segments
    }
}

/// What a job run's assignment digest hashes besides the app, run and attempt
/// its proof names: every field of the assignment but the run token and the
/// wrapped noise seed. The argument bytes are given by hash, and `caller` is the
/// assignment's encoding of the caller, in lowercase hex. (== mero-js `JobAssignment`.)
public struct JobAssignment: Codable, Sendable, Equatable {
    public var method: String
    public var argsSha256: String
    public var bundle: String
    public var caller: String
    public var owner: String
    public var startTsMs: String
    public var fuel: String
    public var memoryMib: UInt32
    public var wallSecs: UInt32
    public var inputs: [ReceiptFileRef]
}

/// The rest of what a job's report signs: the result's hash, the failure
/// text, each output's segment hashes, the module log, and what its assignment
/// digest hashes. (== mero-js `JobEvidence`.)
public struct JobEvidence: Codable, Sendable, Equatable {
    public var resultSha256: String
    public var message: String?
    public var segments: [[String]]
    public var log: JobOutput?
    public var assignment: JobAssignment?
    /// What the run was started as: `<method>`, or `<package>@<version>:<method>` (version 2 only).
    public var reference: String?
}

/// What one step run's proof records: which job node ran which assignment,
/// and what came out. (== mero-js `StepRunProof`.)
public struct StepRunProof: Codable, Sendable, Equatable {
    public var run: String
    public var step: String
    public var index: UInt32
    public var outcome: String
    public var attempt: UInt32
    public var node: UInt64?
    public var jobKey: String?
    public var assignmentDigest: String?
    public var reportSha256: String?
    public var signature: String?
    public var outputs: [ReceiptFileRef]
    public var usage: ReceiptUsage
    /// What the job's report signs that the fields above do not (version 2 only).
    public var job: JobEvidence?
}

/// A run answered from the step cache: it ran nothing, so it has no proof. (== mero-js `CachedRun`.)
public struct CachedRun: Codable, Sendable, Equatable {
    public var index: UInt32
    public var cached: Bool
    public var cacheKey: String
}

/// One run of a step: cached, or proven. (Core's untagged `RunEntry`.)
public enum ReceiptRun: Codable, Sendable, Equatable {
    case cached(CachedRun)
    case proof(StepRunProof)

    public init(from decoder: Decoder) throws {
        if let cached = try? CachedRun(from: decoder) {
            self = .cached(cached)
        } else {
            self = .proof(try StepRunProof(from: decoder))
        }
    }

    public func encode(to encoder: Encoder) throws {
        switch self {
        case .cached(let run): try run.encode(to: encoder)
        case .proof(let run): try run.encode(to: encoder)
        }
    }

    var index: UInt32 {
        switch self {
        case .cached(let run): return run.index
        case .proof(let run): return run.index
        }
    }
}

/// One step of a receipt. (== mero-js `StepReceipt`.)
public struct StepReceipt: Codable, Sendable, Equatable {
    public var status: String
    public var reason: String?
    public var runs: [ReceiptRun]
}

/// What the node states about a finished pipeline run (core's
/// `PipelineReceipt`), as parsed from the bytes its signature covers.
/// `cluster` is the cluster identity key, hex. (== mero-js `PipelineReceipt`.)
public struct PipelineReceipt: Codable, Sendable, Equatable {
    public var version: UInt32
    public var cluster: String
    public var app: String
    public var run: String
    public var pipeline: String
    public var release: String
    public var pipelineHash: String
    public var modules: [String: String]
    public var inputs: [String: [ReceiptFileRef]]
    public var params: [String: JSONValue]
    public var state: String
    public var startTsMs: UInt64
    public var endTsMs: UInt64
    public var steps: [String: StepReceipt]
    public var costSoFar: String?
    /// Each job key a proof names, its job node's attestation (version 2 only).
    public var jobAttestations: [String: JSONValue]?
}

/// A file a job's runner delivered to its app. (== core `Delivered`.)
public struct ReceiptDelivered: Codable, Sendable, Equatable {
    public var index: UInt32
    public var name: String
    public var file: ReceiptFileRef
}

/// What a job used in all, as decimal strings. (== core `JobUsage`.)
public struct JobReceiptUsage: Codable, Sendable, Equatable {
    public var fuel: String
    public var wallMs: String
}

/// What the node states about an ended job (core's `JobReceipt`), as parsed
/// from the bytes its signature covers. `cluster` is the cluster identity key, hex.
public struct JobReceipt: Codable, Sendable, Equatable {
    public var version: UInt32
    public var cluster: String
    public var app: String
    public var job: String
    public var release: String
    public var runner: String
    public var state: String
    public var reason: String?
    public var createdTsMs: UInt64
    /// The submitter as a run's assignment encodes its caller, hex (version 2 only).
    public var submitter: String?
    /// The app's owner every run's assignment names (version 2 only).
    public var owner: String?
    public var yaml: ReceiptFileRef
    public var inputs: [ReceiptFileRef]
    public var modules: [String: String]
    public var deliveries: [ReceiptDelivered]
    public var runs: [StepRunProof]
    public var usage: JobReceiptUsage
    /// Each job key a proof names, its job node's attestation (version 2 only).
    public var jobAttestations: [String: JSONValue]?
}

/// Every replica of an app, attested: its receipt key by node id, the
/// governance they all attest (its canonical fields), and the cluster name
/// every quote bound. (== mero-js `AttestedCluster`.)
public struct AttestedCluster: Sendable, Equatable {
    public var keys: [UInt64: Data]
    public var governance: [String: String]
    public var cluster: String
}

/// One job report's signed fields, in the order ``reportMessage(_:)`` writes
/// them (core's `ReportFields`). (== mero-js `ReportFields`.)
public struct ReportFields: Codable, Sendable, Equatable {
    /// SHA-256 of the assignment message the job ran (hex).
    public var assignment: String
    public var app: String
    public var run: String
    public var attempt: UInt32
    /// `nil` for a done report, else why it failed.
    public var reason: String?
    public var message: String
    public var resultSha256: String
    public var outputs: [JobOutput]
    /// CPU micros, GiB micros, fuel, as decimal strings.
    public var usage: [String]
    public var log: JobOutput?

    public init(
        assignment: String, app: String, run: String, attempt: UInt32, reason: String?, message: String,
        resultSha256: String, outputs: [JobOutput], usage: [String], log: JobOutput?
    ) {
        self.assignment = assignment
        self.app = app
        self.run = run
        self.attempt = attempt
        self.reason = reason
        self.message = message
        self.resultSha256 = resultSha256
        self.outputs = outputs
        self.usage = usage
        self.log = log
    }
}

// MARK: - Bindings

private let pipelineReceiptDomain = Data("calimero.pipeline.receipt.v1\0".utf8)
private let jobReceiptDomain = Data("calimero.job.receipt.v1\0".utf8)
private let jobReportDomain = Data("calimero.compute.report.v1\0".utf8)
private let jobReportLogDomain = Data("calimero.compute.report.log.v1\0".utf8)
private let jobAssignmentDomain = Data("calimero.compute.assignment.digest.v1\0".utf8)
private let jobKeyDomain = Data("calimero.tee-attest.job-key.v1".utf8)
private let receiptKeyDomain = Data("calimero.tee-attest.receipt-key.v3".utf8)
private let receiptVersionSigned: UInt32 = 1
private let receiptVersionJobs: UInt32 = 2
/// The `modules` name of the app's own compute component.
private let selfModule = "self"
private let jobFailReasons: Set<String> = ["fuel", "memory", "trap", "app-error", "integrity", "cancelled"]
private let leaderFailReasons: Set<String> = ["lost", "refused", "timeout", "quota", "not-granted", "too-large"]
/// Leader reasons whose proof may carry the job's signed report of the same reason (a wall-capped attempt).
private let signedLeaderReasons: Set<String> = ["timeout"]

/// Equality by code units: Swift's `String ==` folds canonical equivalents (the Kelvin sign equals "K").
private func same(_ a: String, _ b: String) -> Bool { a.utf8.elementsEqual(b.utf8) }

/// A file as a set member by the code units of its fields, which `ReceiptFileRef`'s `Hashable` does not use.
private func fileKey(_ f: ReceiptFileRef) -> [[UInt8]] {
    [Array(f.id.utf8), Array(String(f.size).utf8), Array(f.sha256.utf8)]
}

private func prefixed(_ text: String) -> Data {
    let bytes = Data(text.utf8)
    return BigEndian.u32(UInt32(bytes.count)) + bytes
}

/// The bytes a receipt-key quote binds of the governance: its JSON, fields in
/// declaration order, the later ones only when not their default (core's
/// `Governance::canonical`). (== mero-js `governanceCanonical`.)
public func governanceCanonical(_ governance: JSONValue) throws -> Data {
    guard case .object(let g) = governance else { throw ReceiptError("the governance is not an object") }
    func one(_ label: String, _ allowed: [String], _ fallback: String? = nil) throws -> String {
        if g[label] == nil, let fallback { return fallback }
        guard case .string(let value)? = g[label], allowed.contains(value) else {
            throw ReceiptError("the governance's \(label) is not one of \(allowed.joined(separator: ", "))")
        }
        return value
    }
    var fields: [(String, String)] = [
        ("releases", try one("releases", ["owner", "operator"])),
        ("appUpgrades", try one("appUpgrades", ["owner", "operator"])),
        ("outbound", try one("outbound", ["owner", "operator"])),
    ]
    let deployments = try one("deployments", ["open", "granted"], "open")
    if deployments != "open" { fields.append(("deployments", deployments)) }
    let deployers = try one("deployers", ["operator", "owner"], "operator")
    if deployers != "operator" { fields.append(("deployers", deployers)) }
    let signUp = try one("signUp", ["open", "invite", "closed"], "open")
    if signUp != "open" { fields.append(("signUp", signUp)) }
    return Data(("{" + fields.map { "\"\($0.0)\":\"\($0.1)\"" }.joined(separator: ",") + "}").utf8)
}

/// What a receipt-key quote binds after its nonce (core's
/// `receipt_key_binding`, `receipt-key.v3`): the key, the cluster's
/// governance, and the cluster (u32-BE length-prefixed) and node id (u64 BE).
/// (== mero-js `receiptKeyBinding`, as bytes.)
public func receiptKeyBinding(_ receiptKey: Data, governance: JSONValue, cluster: String, node: UInt64) throws -> Data {
    let g = sha256(try governanceCanonical(governance))
    return sha256(receiptKeyDomain + receiptKey + g + prefixed(cluster) + BigEndian.u64(node))
}

/// What a job-node attestation's quote binds after the nonce (core's
/// `job_key_binding`): both keys, the release and cluster (length-prefixed),
/// the node id, and the cluster identity when there is one.
/// (== mero-js `jobKeyBinding`, as bytes.)
public func jobKeyBinding(
    transportKey: Data, jobKey: Data, release: String, cluster: String, node: UInt64, clusterIdentity: Data?
) -> Data {
    sha256(
        jobKeyDomain + transportKey + jobKey + prefixed(release) + prefixed(cluster) + BigEndian.u64(node)
            + (clusterIdentity ?? Data()))
}

/// The 32 bytes of a hash spelled as the wire spells it: 64 lowercase hex digits (core's `hash_bytes`).
private func hashBytes(_ text: String) throws -> Data {
    guard text.utf8.count == 64, text.utf8.allSatisfy(Hex.isLowerHexDigit),
        let bytes = try? Hex.decode(text, label: "hash", bytes: 32)
    else { throw ReceiptError("a hash is 64 lowercase hex digits") }
    return bytes
}

/// Hex as core's `hex::decode` reads it (either case), of exactly `bytes` bytes: no trimming, nothing else.
private func strictHex(_ value: JSONValue?, _ label: String, _ bytes: Int) throws -> Data {
    guard case .string(let text)? = value, text.utf8.count == bytes * 2,
        text.utf8.allSatisfy({ Hex.isLowerHexDigit($0) || (0x41...0x46).contains($0) }),
        let data = try? Hex.decode(text, label: label, bytes: bytes)
    else { throw ReceiptError("\(label) is not \(bytes) bytes of hex") }
    return data
}

/// A node id: a non-negative safe integer, as a JSON number.
private func nodeId(_ value: JSONValue?, _ label: String) throws -> UInt64 {
    guard case .number(let n)? = value, n >= 0, n <= 9_007_199_254_740_991, n == n.rounded() else {
        throw ReceiptError("\(label) is not a node id")
    }
    return UInt64(n)
}

/// A decimal `u64` as the receipt spells usage: its digits without a leading zero.
private func decimal(_ text: String) throws -> UInt64 {
    guard text.utf8.allSatisfy({ (0x30...0x39).contains($0) }), let n = UInt64(text), String(n) == text else {
        throw ReceiptError("\(CanonicalJSON.quote(text)) is not a decimal integer")
    }
    return n
}

private func outputBytes(_ o: JobOutput) throws -> Data {
    var out = try hashBytes(o.id) + BigEndian.u64(o.size) + hashBytes(o.sha256)
    out += BigEndian.u32(UInt32(o.segments.count))
    for segment in o.segments { out += try hashBytes(segment) }
    return out
}

/// The bytes a job node signs for one report (core's `report_message`): the
/// domain, the assignment digest, the length-prefixed app, run, reason and
/// message, the result's hash, the outputs, the usage, then the log after its
/// own domain; integers big-endian, hashes as their 32 bytes.
/// (== mero-js `reportMessage`.)
public func reportMessage(_ f: ReportFields) throws -> Data {
    guard f.usage.count == 3 else { throw ReceiptError("usage is three numbers") }
    var out = jobReportDomain + (try hashBytes(f.assignment))
    out += prefixed(f.app) + prefixed(f.run) + BigEndian.u32(f.attempt)
    out += Data([f.reason == nil ? 0 : 1]) + prefixed(f.reason ?? "") + prefixed(f.message)
    out += try hashBytes(f.resultSha256)
    out += BigEndian.u32(UInt32(f.outputs.count))
    for output in f.outputs { out += try outputBytes(output) }
    for n in f.usage { out += BigEndian.u64(try decimal(n)) }
    if let log = f.log { out += jobReportLogDomain + (try outputBytes(log)) }
    return out
}

/// The bytes whose SHA-256 is a job run's assignment digest (core's
/// `job_assignment_message`): the domain, the length-prefixed app and run, the
/// attempt, the length-prefixed method, the hashes as their 32 bytes, the
/// length-prefixed caller bytes and owner, the clock and budget big-endian, then
/// the inputs (id, size, SHA-256) behind their count. (== mero-js `jobAssignmentMessage`.)
public func jobAssignmentMessage(app: String, run: String, attempt: UInt32, _ a: JobAssignment) throws -> Data {
    guard a.caller.utf8.count % 2 == 0, a.caller.utf8.allSatisfy(Hex.isLowerHexDigit),
        let caller = try? Hex.decodeUnsized(a.caller, label: "caller")
    else { throw ReceiptError("the caller is not lowercase hex") }
    var out = jobAssignmentDomain + prefixed(app) + prefixed(run) + BigEndian.u32(attempt)
    out += prefixed(a.method) + (try hashBytes(a.argsSha256)) + (try hashBytes(a.bundle))
    out += BigEndian.u32(UInt32(caller.count)) + caller + prefixed(a.owner)
    out += BigEndian.u64(try decimal(a.startTsMs)) + BigEndian.u64(try decimal(a.fuel))
    out += BigEndian.u32(a.memoryMib) + BigEndian.u32(a.wallSecs) + BigEndian.u32(UInt32(a.inputs.count))
    for input in a.inputs {
        out += try hashBytes(input.id) + BigEndian.u64(input.size) + hashBytes(input.sha256)
    }
    return out
}

/// The bytes a receipt's signature covers (core's `receipt_message`): the
/// domain, then the receipt's canonical JSON. (== mero-js `receiptMessage`.)
public func receiptMessage(_ receipt: JSONValue) -> Data {
    pipelineReceiptDomain + Data(ReceiptJCS.string(receipt).utf8)
}

/// The bytes a job receipt's signature covers (core's `job_receipt_message`).
public func jobReceiptMessage(_ receipt: JSONValue) -> Data {
    jobReceiptDomain + Data(ReceiptJCS.string(receipt).utf8)
}

// MARK: - Verifying

/// Checks a receipt-key attestation `doc` as core's `verify_receipt_key`
/// does: its quote binds the key, the governance and the `cluster` and
/// `node` the caller asked for (never the document's own fields, which
/// nothing signs). Answers the key and the governance's canonical fields.
/// (== mero-js `verifyReceiptKey`.)
public func verifyReceiptKey(
    _ doc: JSONValue, nonce: Data, cluster: String, node: UInt64, policy: CloudPolicy,
    session: URLSession = .shared
) async throws -> (key: Data, governance: [String: String]) {
    guard case .string(let quote)? = doc["quote"] else { throw ReceiptError("the attestation carries no quote") }
    guard case .string(let receiptKey)? = doc["receiptKey"], !receiptKey.isEmpty else {
        throw ReceiptError("the attestation names no receipt key")
    }
    guard let governance = doc["governance"], case .object = governance else {
        throw ReceiptError("the attestation names no governance")
    }
    let key = try strictHex(.string(receiptKey), "the receipt key", 32)
    let suffix = try receiptKeyBinding(key, governance: governance, cluster: cluster, node: node)
    try await verifyQuoteBinding(
        quoteDoc(quote, doc), nonce: nonce, suffix: suffix, policy: policy, what: "receipt key", session: session)
    let canonical = try governanceCanonical(governance)
    return (key, try MeroJSON.decode([String: String].self, from: canonical))
}

/// The document `verifyQuoteBinding` judges: the quote and the release it names.
private func quoteDoc(_ quote: String, _ doc: JSONValue) -> AttestationDoc {
    var release: AttestationDoc.Release?
    if case .string(let version)? = doc["release"]?["version"], case .string(let profile)? = doc["release"]?["profile"]
    {
        release = AttestationDoc.Release(version: version, profile: profile)
    }
    return AttestationDoc(quote: quote, transportKey: "", release: release)
}

private func message(_ error: Error) -> String {
    (error as? LocalizedError)?.errorDescription ?? "\(error)"
}

/// Verifies every replica of `app` (core's `Client::verify_app_cluster`):
/// each one's quote over a fresh nonce, held to `policy`, binding its receipt
/// key, the cluster's governance, and the cluster and node id the entry node
/// names. Any replica error, a node id that differs from the document's, or
/// replicas that attest other governance fails the whole check. `fetch`
/// answers `GET /apps/{app}/attestation?nonce=` for a nonce (hex).
func attestAppCluster(
    _ app: String, policy: CloudPolicy, session: URLSession,
    fetch: @Sendable (String) async throws -> JSONValue
) async throws -> AttestedCluster {
    let nonce = randomBytes(32)
    let answer = try await fetch(Hex.encode(nonce))
    guard case .string(let cluster)? = answer["cluster"], case .array(let replicas)? = answer["replicas"] else {
        throw ReceiptError("the node answered a malformed attestation")
    }
    var keys: [UInt64: Data] = [:]
    var governance: [String: String]?
    for replica in replicas {
        guard case .object(let entry) = replica else { throw ReceiptError("a replica entry is not an object") }
        let node = try nodeId(entry["node"], "a replica")
        if let error = entry["error"] {
            let text: String
            if case .string(let s) = error { text = s } else { text = CanonicalJSON.string(error) }
            throw ReceiptError("replica \(node) gave no attestation: \(text)")
        }
        guard let doc = entry["attestation"], case .object = doc else {
            throw ReceiptError("replica \(node) gave neither an attestation nor an error")
        }
        let docNode = try nodeId(doc["node"], "replica \(node)'s document")
        guard docNode == node else { throw ReceiptError("replica \(node) answered as node \(docNode)") }
        let attested: (key: Data, governance: [String: String])
        do {
            attested = try await verifyReceiptKey(
                doc, nonce: nonce, cluster: cluster, node: node, policy: policy, session: session)
        } catch {
            throw ReceiptError("replica \(node): \(message(error))")
        }
        if let governance, governance != attested.governance {
            throw ReceiptError("replica \(node) attests other governance")
        }
        governance = attested.governance
        keys[node] = attested.key
    }
    guard let governance else { throw ReceiptError("no replica of \(app) attested") }
    return AttestedCluster(keys: keys, governance: governance, cluster: cluster)
}

/// Whether `answer` (`GET /apps/{app}/pipeline-runs/{run}/receipt`'s
/// `{ receipt, node, signature }`) is signed by `key` (core's
/// `verify_pipeline_receipt`). Answers the receipt as parsed from the
/// canonical bytes that were verified, checked against core's receipt
/// schema. (== mero-js `verifyReceiptSignature`.)
public func verifyReceiptSignature(_ answer: JSONValue, key: Data) throws -> PipelineReceipt {
    try verifiedReceipt(answer, key: key, domain: pipelineReceiptDomain, what: "pipeline receipt") {
        try ReceiptSchema.pipelineReceipt($0, "receipt")
    }
}

/// What a caller holds a job receipt to besides its signature: the app and job it is of, and the
/// lowest version.
public struct JobExpect: Sendable, Equatable {
    public let app: String
    public let job: String
    public let minVersion: UInt32

    /// `minVersion` defaults to 2: accepting a version 1 receipt is an explicit `minVersion: 1`.
    public init(app: String, job: String, minVersion: UInt32 = 2) {
        (self.app, self.job, self.minVersion) = (app, job, minVersion)
    }
}

/// ``verifyReceiptSignature(_:key:)`` for a job receipt, under its own signature domain
/// (core's `verify_signed_job_receipt`): a known version (1 or 2), at least `expect.minVersion`,
/// of `expect.app` and `expect.job`.
public func verifyJobReceiptSignature(_ answer: JSONValue, key: Data, expect: JobExpect) throws -> JobReceipt {
    let receipt: JobReceipt = try verifiedReceipt(answer, key: key, domain: jobReceiptDomain, what: "job receipt") {
        try ReceiptSchema.jobReceipt($0, "receipt")
    }
    guard receipt.version == receiptVersionSigned || receipt.version == receiptVersionJobs else {
        throw ReceiptError("version \(receipt.version) is not a job receipt version")
    }
    guard receipt.version >= expect.minVersion else {
        throw ReceiptError("the receipt is version \(receipt.version), below the \(expect.minVersion) expected")
    }
    guard same(receipt.app, expect.app), same(receipt.job, expect.job) else {
        throw ReceiptError(
            "the receipt is of job \(receipt.job) of app \(receipt.app), not job \(expect.job) of app \(expect.app)")
    }
    return receipt
}

/// The one-call job receipt check (core's client): the signature, the app, job and version it is
/// held to, then every run (``verifyJobRuns(_:)``), answering the receipt and each job key that
/// signed a report with its node. A version 1 receipt (`expect.minVersion` 1) carries nothing the
/// run checks can hold, so it is refused unless `skipRuns` opts out of them, which answers no keys.
/// Whose key each is (``verifyJobRunAttestation``) is for the caller to verify.
public func verifyJobReceipt(
    _ answer: JSONValue, key: Data, expect: JobExpect, skipRuns: Bool = false
) throws -> (receipt: JobReceipt, keys: [String: UInt64]) {
    let receipt = try verifyJobReceiptSignature(answer, key: key, expect: expect)
    guard !skipRuns else { return (receipt, [:]) }
    return (receipt, try verifyJobRuns(receipt))
}

private func verifiedReceipt<T: Decodable>(
    _ answer: JSONValue, key: Data, domain: Data, what: String, schema: (JSONValue) throws -> Void
) throws -> T {
    guard case .object(let fields) = answer else { throw ReceiptError("the receipt answer is not an object") }
    if let unknown = fields.keys.sorted().first(where: { !["receipt", "node", "signature"].contains($0) }) {
        throw ReceiptError("the receipt answer's \(unknown) is not a known field")
    }
    let signature = try strictHex(fields["signature"], "the signature", 64)
    guard let receipt = fields["receipt"] else { throw ReceiptError("the receipt answer carries no receipt") }
    let canonical = Data(ReceiptJCS.string(receipt).utf8)
    guard Ed25519.verify(publicKey: key, signature: signature, message: domain + canonical) else {
        throw ReceiptError("the receipt is not signed by that key")
    }
    let parsed: JSONValue
    do {
        parsed = try MeroJSON.decode(JSONValue.self, from: canonical)
    } catch {
        throw ReceiptError("the receipt is not JSON")
    }
    try schema(parsed)
    do {
        return try MeroJSON.decode(T.self, from: canonical)
    } catch {
        throw ReceiptError("the receipt does not read as a \(what)")
    }
}

/// The reason a job signed for `outcome`: `.signed(nil)` when done, or
/// `nil` for an end only the leader gives.
private func signedReason(_ outcome: String, reported: Bool) throws -> String?? {
    if outcome == "done" { return .some(nil) }
    if outcome == "cancelled" { return reported ? .some("cancelled") : nil }
    let bad = ReceiptError("the outcome \(CanonicalJSON.quote(outcome)) is not one a run ends with")
    guard outcome.hasPrefix("failed:") else { throw bad }
    let reason = String(outcome.dropFirst("failed:".count))
    if jobFailReasons.contains(reason) { return .some(reason) }
    guard leaderFailReasons.contains(reason) else { throw bad }
    return reported && signedLeaderReasons.contains(reason) ? .some(reason) : nil
}

/// Checks one step run's proof (core's `check_proof`): it is the run the
/// receipt's run, step and index name, and either the leader ended it (no
/// report, outputs or usage) or its job node signed a report that says
/// exactly what the proof says (a wall-capped `failed:timeout` may carry its
/// job's signed `timeout` report). Answers the job key and node of a signed one.
private func checkProof(
    _ receipt: PipelineReceipt, _ step: String, _ p: StepRunProof
) throws -> (key: String, node: UInt64)? {
    let expected = "\(receipt.run).\(step).\(p.index)"
    guard same(p.run, expected), same(p.step, step) else {
        throw ReceiptError("the proof of \(p.run) is listed as \(expected)")
    }
    return try checkReport(receipt.app, p)
}

/// What ``checkProof(_:_:_:)`` says of a proof once it is known to be the run's own:
/// the checks on what the leader or the job signed, with `app` the report names.
private func checkReport(_ app: String, _ p: StepRunProof) throws -> (key: String, node: UInt64)? {
    let reported = p.signature != nil
    guard let signed = try signedReason(p.outcome, reported: reported) else {
        let zero = [p.usage.cpuMicros, p.usage.gibMicros, p.usage.fuel].allSatisfy { $0 == "0" }
        if reported || p.reportSha256 != nil || p.job != nil || !p.outputs.isEmpty || !zero {
            throw ReceiptError("\(p.run) ended \(p.outcome) by the leader, yet names a report, outputs or usage")
        }
        return nil
    }
    func missing(_ what: String) -> ReceiptError {
        ReceiptError("\(p.run) ended \(p.outcome) but its proof has no \(what)")
    }
    guard let node = p.node else { throw missing("job node") }
    guard let jobKey = p.jobKey else { throw missing("job key") }
    guard let assignment = p.assignmentDigest else { throw missing("assignment digest") }
    guard let reportSha256 = p.reportSha256 else { throw missing("report hash") }
    guard let signature = p.signature else { throw missing("report signature") }
    guard let job = p.job else { throw missing("job evidence (it ended before receipts carried it)") }
    guard job.segments.count == p.outputs.count else {
        throw ReceiptError(
            "\(p.run): the job evidence lists segments for \(job.segments.count) outputs, the proof \(p.outputs.count)")
    }
    let outputs = zip(p.outputs, job.segments).map {
        JobOutput(id: $0.id, size: $0.size, sha256: $0.sha256, segments: $1)
    }
    let report: Data
    do {
        report = try reportMessage(
            ReportFields(
                assignment: assignment, app: app, run: p.run, attempt: p.attempt, reason: signed,
                message: job.message ?? "", resultSha256: job.resultSha256, outputs: outputs,
                usage: [p.usage.cpuMicros, p.usage.gibMicros, p.usage.fuel], log: job.log))
    } catch {
        throw ReceiptError("\(p.run): \(message(error))")
    }
    guard Hex.encode(sha256(report)) == reportSha256 else {
        throw ReceiptError("\(p.run): the report hash is not that of what the proof says")
    }
    let key = try hashBytes(jobKey)
    guard signature.utf8.count == 128, let sig = try? Hex.decode(signature, label: "signature", bytes: 64),
        !signature.contains(where: \.isWhitespace)
    else { throw ReceiptError("\(p.run): the report signature is not 64 bytes of hex") }
    guard Ed25519Strict.verify(publicKey: key, message: report, signature: sig) else {
        throw ReceiptError("\(p.run): the job key did not sign what the proof says")
    }
    return (jobKey, node)
}

/// Checks every step run's proof of a version 2 receipt (core's
/// `verify_job_reports`), each step's runs listed once in index order, and
/// answers each job key that signed a report with the node it ran on; a key
/// named on two nodes is refused. Whose key each is (its attestation) is for
/// the caller to verify. What a job signed is proven; the rest (step and run
/// states, cached runs, and the node and key a leader-ended run names) is the
/// signing replica's word. (== mero-js `verifyJobReports`.)
public func verifyJobReports(_ receipt: PipelineReceipt) throws -> [String: UInt64] {
    guard receipt.version == receiptVersionJobs else {
        throw ReceiptError(
            "the receipt is version \(receipt.version); only version \(receiptVersionJobs) carries what each job signed"
        )
    }
    var keys: [String: UInt64] = [:]
    for step in receipt.steps.keys.sorted() {
        for (i, entry) in (receipt.steps[step]?.runs ?? []).enumerated() {
            guard entry.index == i else {
                throw ReceiptError("step \(step) lists run \(entry.index) where run \(i) belongs")
            }
            switch entry {
            case .cached(let run):
                guard run.cached else { throw ReceiptError("step \(step) run \(i) is listed as not cached") }
            case .proof(let proof):
                guard let proved = try checkProof(receipt, step, proof) else { continue }
                if let other = keys[proved.key], other != proved.node {
                    throw ReceiptError("job key \(proved.key) is named on two nodes")
                }
                keys[proved.key] = proved.node
            }
        }
    }
    return keys
}

/// What a run's job-signed report binds, held to the job (core's
/// `check_assignment`): its assignment evidence hashes to the digest the report
/// names, runs the method and module it was started as for the job's submitter and
/// owner, and reads only files the receipt names as an input, the yaml or an output of an earlier run (`known`).
private func checkAssignment(_ receipt: JobReceipt, _ known: Set<[[UInt8]]>, _ p: StepRunProof) throws {
    guard let a = p.job?.assignment else { throw ReceiptError("\(p.run) has no assignment evidence") }
    let hashed: Data
    do {
        hashed = try jobAssignmentMessage(app: receipt.app, run: p.run, attempt: p.attempt, a)
    } catch {
        throw ReceiptError("\(p.run): \(message(error))")
    }
    guard Hex.encode(sha256(hashed)) == p.assignmentDigest else {
        throw ReceiptError("\(p.run): the assignment evidence does not hash to the digest the job signed")
    }
    let reference = p.job?.reference ?? ""
    let (module, method): (String, String)
    if let colon = reference.firstIndex(of: ":") {
        let release = String(reference[..<colon])
        (module, method) =
            release.contains("@") ? (release, String(reference[reference.index(after: colon)...])) : ("", "")
    } else {
        (module, method) = (selfModule, reference)
    }
    let pinned = receipt.modules.first { same($0.key, module) }?.value
    guard !method.isEmpty, same(method, a.method), pinned.map({ same($0, a.bundle) }) ?? false else {
        throw ReceiptError("\(p.run) did not run the method and module it was started as")
    }
    guard same(a.caller, receipt.submitter ?? ""), same(a.owner, receipt.owner ?? "") else {
        throw ReceiptError("\(p.run) ran for a caller or owner the job does not name")
    }
    if let input = a.inputs.first(where: { !known.contains(fileKey($0)) }) {
        throw ReceiptError("\(p.run) read file \(input.id), which is no input of the job nor output of an earlier run")
    }
}

/// Checks every run of a version 2 job receipt (core's `verify_job_runs`): each
/// is one of the job's own runs, listed once in start order, and carries what its
/// job node signed (`checkReport`) over an assignment that ran a pinned module on
/// files of the job (`checkAssignment`). Answers each job key that signed a report
/// with its node; a key named on two nodes is refused. Whose key each is
/// (``verifyJobRunAttestation``) is for the caller to verify.
public func verifyJobRuns(_ receipt: JobReceipt) throws -> [String: UInt64] {
    guard receipt.version == receiptVersionJobs else {
        throw ReceiptError(
            "the receipt is version \(receipt.version); only version \(receiptVersionJobs) carries what each job signed"
        )
    }
    var keys: [String: UInt64] = [:]
    var last: (UInt32, UInt32)?
    var known = Set(([receipt.yaml] + receipt.inputs).map(fileKey))
    for p in receipt.runs {
        guard let at = jobRunPosition(receipt.job, p.run) else {
            throw ReceiptError("\(p.run) is no run of job \(receipt.job)")
        }
        if let last, last >= at { throw ReceiptError("\(p.run) is listed out of start order or twice") }
        last = at
        // A tick has no step and its tick number for index; a step's index is its own.
        let isTick = at.1 == 0
        guard p.index == (isTick ? at.0 : at.1 - 1), !isTick || p.step.isEmpty else {
            throw ReceiptError("the proof of \(p.run) names the wrong step or index")
        }
        defer { known.formUnion(p.outputs.map(fileKey)) }
        guard let proved = try checkReport(receipt.app, p) else { continue }
        try checkAssignment(receipt, known, p)
        if let other = keys[proved.key], other != proved.node {
            throw ReceiptError("job key \(proved.key) is named on two nodes")
        }
        keys[proved.key] = proved.node
    }
    // After the runs, so a run's own refusal is the one reported.
    if receipt.modules.keys.contains(where: \.isEmpty) { throw ReceiptError("the receipt pins a module named empty") }
    return keys
}

/// Where `run` falls in job `job`'s start order: `(tick, 0)` for `<job>:t<tick>`
/// and `(tick, index + 1)` for `<job>:s<tick>.<index>`; nil for any other spelling.
private func jobRunPosition(_ job: String, _ run: String) -> (UInt32, UInt32)? {
    guard run.hasPrefix("\(job):") else { return nil }
    let rest = run.dropFirst(job.count + 1)
    let position: (UInt32, UInt32)
    if rest.hasPrefix("t") {
        guard let tick = UInt32(rest.dropFirst()) else { return nil }
        position = (tick, 0)
    } else if rest.hasPrefix("s") {
        let parts = rest.dropFirst().split(separator: ".", maxSplits: 1, omittingEmptySubsequences: false)
        guard parts.count == 2, let tick = UInt32(parts[0]), let index = UInt32(parts[1]), index < UInt32.max else {
            return nil
        }
        position = (tick, index + 1)
    } else {
        return nil
    }
    let spelled = position.1 == 0 ? "\(job):t\(position.0)" : "\(job):s\(position.0).\(position.1 - 1)"
    return same(spelled, run) ? position : nil
}

/// Checks that `receipt` carries the attestation of job key `key`: a job
/// node's quote, under `policy`, binding that key to node `node` of
/// `cluster` taking work from the cluster identity the receipt names.
private func verifyJobAttestation(
    _ receipt: PipelineReceipt, cluster: String, key: String, node: UInt64, policy: CloudPolicy,
    session: URLSession
) async throws {
    try await verifyJobKeyAttestation(
        receipt.jobAttestations, identity: receipt.cluster, cluster: cluster, key: key, node: node, policy: policy,
        session: session)
}

/// ``verifyJobAttestation(_:cluster:key:node:policy:session:)`` for a job receipt.
func verifyJobRunAttestation(
    _ receipt: JobReceipt, cluster: String, key: String, node: UInt64, policy: CloudPolicy, session: URLSession
) async throws {
    try await verifyJobKeyAttestation(
        receipt.jobAttestations, identity: receipt.cluster, cluster: cluster, key: key, node: node, policy: policy,
        session: session)
}

private func verifyJobKeyAttestation(
    _ docs: [String: JSONValue]?, identity: String, cluster: String, key: String, node: UInt64,
    policy: CloudPolicy, session: URLSession
) async throws {
    guard let doc = docs?[key] else {
        throw ReceiptError("the receipt carries no attestation for it")
    }
    guard doc["jobKey"] == .string(key) else { throw ReceiptError("its attestation is another key's") }
    let docNode = doc["node"]?.doubleValue
    let docCluster = doc["cluster"]?.stringValue
    guard docNode == Double(node), docCluster == cluster else {
        throw ReceiptError(
            "it is attested as node \(docNode.map { ReceiptJCS.number($0) } ?? "undefined") of cluster "
                + "\(docCluster ?? "undefined"), not node \(node) of \(cluster)")
    }
    guard doc["clusterIdentity"] == .string(identity) else {
        throw ReceiptError("its job node takes work from another cluster identity")
    }
    let nonce: Data
    do {
        nonce = try hashBytes(doc["nonce"]?.stringValue ?? "")
    } catch {
        throw ReceiptError("its attestation's nonce is not 32 bytes of hex")
    }
    let version = doc["release"]?["version"]?.stringValue ?? ""
    let binding = jobKeyBinding(
        transportKey: try strictHex(doc["transportKey"], "the transport key", 32),
        jobKey: try Hex.decode(key, label: "the job key", bytes: 32), release: version, cluster: cluster,
        node: node, clusterIdentity: try strictHex(doc["clusterIdentity"], "the cluster identity", 32))
    try await verifyQuoteBinding(
        quoteDoc(doc["quote"]?.stringValue ?? "", doc), nonce: nonce, suffix: binding, policy: policy,
        what: "job key", session: session)
}

/// Checks that the node that answered holds a receipt key attested under
/// `policy` (`attested`), signed `answer` with it, that the receipt is for
/// `app` and `run`, that every job report it names is signed by its job key
/// (``verifyJobReports(_:)``), and that each such key is a job node's of the
/// attested cluster and the receipt's cluster identity, under `policy`. A
/// version 1 receipt is refused. Answers the receipt.
func checkPipelineReceipt(
    _ attested: AttestedCluster, app: String, run: String, answer: JSONValue, policy: CloudPolicy,
    session: URLSession
) async throws -> PipelineReceipt {
    guard case .object = answer else { throw ReceiptError("the receipt answer is not an object") }
    let node = try nodeId(answer["node"], "the receipt answer")
    guard let key = attested.keys[node] else { throw ReceiptError("node \(node) is not an attested replica of \(app)") }
    let receipt = try verifyReceiptSignature(answer, key: key)
    guard receipt.app == app else { throw ReceiptError("the receipt is for app \(receipt.app), not \(app)") }
    guard receipt.run == run else { throw ReceiptError("the receipt is for run \(receipt.run), not \(run)") }
    for (jobKey, jobNode) in try verifyJobReports(receipt).sorted(by: { $0.key < $1.key }) {
        do {
            try await verifyJobAttestation(
                receipt, cluster: attested.cluster, key: jobKey, node: jobNode, policy: policy, session: session)
        } catch {
            throw ReceiptError("job key \(jobKey): \(message(error))")
        }
    }
    return receipt
}

// MARK: - Ed25519 as `verify_strict`

/// Ed25519 as core's `verify_strict` reads it: a non-canonical S and a
/// small-order key or R are refused as well as a bad signature.
enum Ed25519Strict {
    /// The group order L, little-endian.
    private static let order: [UInt8] = [
        0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ]

    /// Every encoding of a point of order dividing 8 (its y read mod p, either sign).
    static let smallOrder: Set<Data> = {
        let ys = [
            "0100000000000000000000000000000000000000000000000000000000000000",  // identity
            "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",  // order 2
            "0000000000000000000000000000000000000000000000000000000000000000",  // order 4
            "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",  // order 8
            "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",  // order 8
            "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",  // p ≡ 0
            "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",  // p + 1 ≡ 1
        ]
        var out = Set<Data>()
        for y in ys {
            guard var bytes = try? Hex.decode(y, label: "point", bytes: 32) else { continue }
            out.insert(bytes)
            bytes[31] ^= 0x80
            out.insert(bytes)
        }
        return out
    }()

    static func isSmallOrder(_ encoded: Data) -> Bool { smallOrder.contains(Data(encoded)) }

    /// Whether the scalar S (little-endian) is below the group order.
    static func isCanonical(_ s: Data) -> Bool {
        let bytes = Array(s)
        for i in stride(from: 31, through: 0, by: -1) where bytes[i] != order[i] {
            return bytes[i] < order[i]
        }
        return false
    }

    static func verify(publicKey: Data, message: Data, signature: Data) -> Bool {
        guard publicKey.count == 32, signature.count == 64 else { return false }
        let r = Data(signature.prefix(32))
        let s = Data(signature.suffix(32))
        guard isCanonical(s), !isSmallOrder(publicKey), !isSmallOrder(r) else { return false }
        return Ed25519.verify(publicKey: publicKey, signature: signature, message: message)
    }
}

// MARK: - Canonical JSON (RFC 8785)

/// RFC 8785 canonical JSON, as core canonicalizes a receipt: every number
/// as an f64 written as ECMAScript writes it, object keys in UTF-16 order.
enum ReceiptJCS {
    static func string(_ value: JSONValue) -> String {
        var out = ""
        write(value, into: &out)
        return out
    }

    private static func write(_ value: JSONValue, into out: inout String) {
        switch value {
        case .null: out += "null"
        case .bool(let b): out += b ? "true" : "false"
        case .number(let n): out += number(n)
        case .string(let s): out += CanonicalJSON.quote(s)
        case .array(let items):
            out += "["
            for (i, item) in items.enumerated() {
                if i > 0 { out += "," }
                write(item, into: &out)
            }
            out += "]"
        case .object(let fields):
            out += "{"
            let keys = fields.keys.sorted { Array($0.utf16).lexicographicallyPrecedes(Array($1.utf16)) }
            for (i, key) in keys.enumerated() {
                if i > 0 { out += "," }
                out += CanonicalJSON.quote(key) + ":"
                write(fields[key] ?? .null, into: &out)
            }
            out += "}"
        }
    }

    /// `n` as ECMAScript's `Number.prototype.toString` writes it: the
    /// shortest digits that read back as `n`, in plain notation from 1e-6 up
    /// to 1e21, exponent notation outside.
    static func number(_ n: Double) -> String {
        if n == 0 || !n.isFinite { return "0" }
        if n < 0 { return "-" + number(-n) }
        // Swift's description is the shortest round-trip digits too, in its own layout.
        let text = "\(n)"
        let parts = text.split(separator: "e", maxSplits: 1)
        let exponent = parts.count > 1 ? Int(parts[1]) ?? 0 : 0
        let mantissa = parts[0].split(separator: ".", omittingEmptySubsequences: false)
        let whole = String(mantissa[0])
        var digits = Array(whole + (mantissa.count > 1 ? String(mantissa[1]) : ""))
        var point = whole.count + exponent
        while digits.first == "0", digits.count > 1 {
            digits.removeFirst()
            point -= 1
        }
        while digits.last == "0", digits.count > 1 { digits.removeLast() }
        let k = digits.count
        let ds = String(digits)
        if k <= point && point <= 21 { return ds + String(repeating: "0", count: point - k) }
        if 0 < point && point <= 21 { return String(digits[..<point]) + "." + String(digits[point...]) }
        if -6 < point && point <= 0 { return "0." + String(repeating: "0", count: -point) + ds }
        let e = point - 1
        let head = String(digits[0]) + (k > 1 ? "." + String(digits[1...]) : "")
        return head + "e" + (e < 0 ? "-" : "+") + String(abs(e))
    }
}

// MARK: - Core's receipt schema

/// The receipt's schema, as core's serde types read it: `deny_unknown_fields`,
/// required fields, typed values. Every refusal reads `the receipt's <path> …`.
enum ReceiptSchema {
    typealias Check = @Sendable (JSONValue, String) throws -> Void

    static func fail(_ path: String, _ what: String) -> ReceiptError {
        ReceiptError("the receipt's \(path) \(what)")
    }

    static let str: Check = { v, p in
        guard case .string = v else { throw fail(p, "is not a string") }
    }
    static let bool: Check = { v, p in
        guard case .bool = v else { throw fail(p, "is not a boolean") }
    }
    static let anything: Check = { _, _ in }
    static let obj: Check = { v, p in
        guard case .object = v else { throw fail(p, "is not an object") }
    }

    static func uint(_ max: Double) -> Check {
        { v, p in
            guard case .number(let n) = v, n == n.rounded(), n >= 0, n <= max else {
                throw fail(p, "is not an unsigned integer in range")
            }
        }
    }

    static let u32 = uint(4_294_967_295)
    // 2^64 itself is not a u64; the largest f64 below it is.
    static let u64: Check = { v, p in
        guard case .number(let n) = v, n == n.rounded(), n >= 0, n < 18_446_744_073_709_551_616.0 else {
            throw fail(p, "is not an unsigned integer in range")
        }
    }

    static func list(_ item: @escaping Check) -> Check {
        { v, p in
            guard case .array(let items) = v else { throw fail(p, "is not an array") }
            for (i, x) in items.enumerated() { try item(x, "\(p)[\(i)]") }
        }
    }

    static func map(_ value: @escaping Check) -> Check {
        { v, p in
            guard case .object(let fields) = v else { throw fail(p, "is not an object") }
            for key in fields.keys.sorted() { try value(fields[key] ?? .null, "\(p).\(key)") }
        }
    }

    /// `optional` fields are Options (null reads as absent); `defaulted` ones
    /// may be absent but never null; an `open` struct allows other fields, as
    /// a serde type without `deny_unknown_fields`.
    static func structure(
        _ required: KeyValuePairs<String, Check>, optional: KeyValuePairs<String, Check> = [:],
        defaulted: KeyValuePairs<String, Check> = [:], open: Bool = false
    ) -> Check {
        let known = Set(required.map(\.key) + optional.map(\.key) + defaulted.map(\.key))
        return { v, p in
            guard case .object(let fields) = v else { throw fail(p, "is not an object") }
            if !open, let unknown = fields.keys.sorted().first(where: { !known.contains($0) }) {
                throw fail("\(p).\(unknown)", "is not a known field")
            }
            for (key, check) in required {
                guard let value = fields[key] else { throw fail("\(p).\(key)", "is missing") }
                try check(value, "\(p).\(key)")
            }
            for (key, check) in optional {
                if let value = fields[key], value != .null { try check(value, "\(p).\(key)") }
            }
            for (key, check) in defaulted {
                if let value = fields[key] { try check(value, "\(p).\(key)") }
            }
        }
    }

    static let fileRef = structure(["id": str, "size": u64, "sha256": str])
    static let jobOutput = structure(["id": str, "size": u64, "sha256": str, "segments": list(str)])
    static let jobAssignment = structure([
        "method": str, "argsSha256": str, "bundle": str, "caller": str, "owner": str, "startTsMs": str, "fuel": str,
        "memoryMib": u32, "wallSecs": u32, "inputs": list(fileRef),
    ])
    static let jobEvidence = structure(
        ["resultSha256": str, "segments": list(list(str))],
        optional: ["log": jobOutput, "assignment": jobAssignment],
        defaulted: ["message": str, "reference": str])
    static let attestationDoc = structure(
        [
            "quote": str, "transportKey": str, "appHash": str, "nonce": str,
            "release": structure(["version": str, "profile": str], open: true), "cluster": str, "node": u64,
            "mock": bool,
        ],
        optional: ["receiptKey": str, "governance": obj, "kms": obj, "jobKey": str, "clusterIdentity": str],
        open: true)
    static let stepRun = structure(
        [
            "run": str, "step": str, "index": u32, "outcome": str, "attempt": u32, "outputs": list(fileRef),
            "usage": structure(["cpuMicros": str, "gibMicros": str, "fuel": str]),
        ],
        optional: [
            "node": u64, "jobKey": str, "assignmentDigest": str, "reportSha256": str, "signature": str,
            "job": jobEvidence,
        ])
    static let cachedRun = structure(["index": u32, "cached": bool, "cacheKey": str])
    // Core's `RunEntry` is untagged: a cached run first, else a step run proof.
    static let runEntry: Check = { v, p in
        do {
            try cachedRun(v, p)
        } catch {
            try stepRun(v, p)
        }
    }
    static let jobReceipt = structure(
        [
            "version": u32, "cluster": str, "app": str, "job": str, "release": str, "runner": str, "state": str,
            "createdTsMs": u64, "yaml": fileRef, "inputs": list(fileRef), "modules": map(str),
            "deliveries": list(structure(["index": u32, "name": str, "file": fileRef])),
            "runs": list(stepRun), "usage": structure(["fuel": str, "wallMs": str]),
        ],
        optional: ["reason": str, "submitter": str, "owner": str],
        defaulted: ["jobAttestations": map(attestationDoc)])
    static let pipelineReceipt = structure(
        [
            "version": u32, "cluster": str, "app": str, "run": str, "pipeline": str, "release": str,
            "pipelineHash": str, "modules": map(str), "inputs": map(list(fileRef)), "params": map(anything),
            "state": str, "startTsMs": u64, "endTsMs": u64,
            "steps": map(structure(["status": str, "runs": list(runEntry)], optional: ["reason": str])),
        ],
        optional: ["costSoFar": str],
        defaulted: ["jobAttestations": map(attestationDoc)])
}
