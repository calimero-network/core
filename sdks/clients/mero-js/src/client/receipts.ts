/**
 * Checking a pipeline run's receipt as core's `calimero-client` does (`Client::verify_app_cluster`,
 * `attest::verify_receipt_key`, `Client::verify_receipt`): the receipt is signed by the answering
 * node's receipt key, and that key is one every replica's quote attests, bound to the cluster and
 * node the entry node names. A quote of the unbound `receipt-key.v2` form is never accepted. A
 * version 2 receipt also proves each job's report: its job key signed what the proof says, and a
 * job node's quote under the client's policy binds that key, node, cluster and cluster identity.
 */

import { concat, fromHex, fromHexUnsized, hex, verifyStrict } from '../crypto/internal.js';
import { governanceCanonical, receiptKeyBinding } from '../recovery/backup-files.js';
import { jcs, type Json } from '../package/pack.js';
import { verifyQuoteBinding, type AttestationDoc, type NodePolicy } from '../runtime/attestation.js';
import type { AppsRoutes } from '../generated/methods.js';
import type { Governance } from './approvals.js';
import { buf } from './recovery-key.js';

const PIPELINE_RECEIPT_DOMAIN = 'calimero.pipeline.receipt.v1\0';
const JOB_RECEIPT_DOMAIN = 'calimero.job.receipt.v1\0';
const SELF_MODULE = 'self';
const LONE_SURROGATE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;
const utf8 = (s: string) => new TextEncoder().encode(s);

/** A receipt-key attestation: the quote binds the key, the governance, and the cluster and node asked for. */
export type ReceiptKeyDoc = AttestationDoc & { receiptKey?: string; governance?: Governance };

/** What `GET /apps/{app}/pipeline-runs/{run}/receipt` answers: the receipt as sent, the signing node, its signature (hex). Checked at run time. */
export interface ReceiptAnswer {
  receipt: unknown;
  node: unknown;
  signature: unknown;
}

/** A file named by id, size and plaintext SHA-256 (hex). */
export interface FileRef {
  id: string;
  size: number;
  sha256: string;
}

/** What one step run's proof records: which job node ran which assignment, and what came out. */
export interface StepRunProof {
  run: string;
  step: string;
  index: number;
  outcome: string;
  attempt: number;
  node?: number | null;
  jobKey?: string | null;
  assignmentDigest?: string | null;
  reportSha256?: string | null;
  signature?: string | null;
  outputs: FileRef[];
  usage: { cpuMicros: string; gibMicros: string; fuel: string };
  /** What the job's report signs that the fields above do not (version 2 only). */
  job?: JobEvidence | null;
}

/** A file as a job's report signs it: id, plaintext size and SHA-256, and each ciphertext segment's SHA-256 (lowercase hex). */
export interface JobOutput {
  id: string;
  size: number;
  sha256: string;
  segments: string[];
}

/**
 * What a job run's assignment digest hashes besides the app, run and attempt its proof names: every field
 * of the assignment but the run token and the wrapped noise seed. The argument bytes are given by hash,
 * and `caller` is the assignment's encoding of the caller, in hex.
 */
export interface JobAssignment {
  method: string;
  argsSha256: string;
  bundle: string;
  caller: string;
  owner: string;
  startTsMs: string;
  fuel: string;
  memoryMib: number;
  wallSecs: number;
  inputs: FileRef[];
}

/** The rest of what a job's report signs: the result's hash, the failure text, each output's segment hashes, the module log, and what its assignment digest hashes. */
export interface JobEvidence {
  resultSha256: string;
  message?: string;
  segments: string[][];
  log?: JobOutput | null;
  assignment?: JobAssignment | null;
  /** What the run was started as: `<method>`, or `<package>@<version>:<method>`. */
  reference?: string;
}

/** A job node's `purpose=jobs` attestation: the quote binds its transport key, job key, release, cluster, node and cluster identity. */
/**
 * A job node's attestation. `scratch` names where it keeps its runs' files (`kms-disk`, `memory` or
 * `sealed`); when present the quote binds it with `kms` ({@link jobScratchBinding}).
 */
export type JobAttestationDoc = AttestationDoc & { jobKey?: string; clusterIdentity?: string; scratch?: string; kms?: Json };

/** A run answered from the step cache: it ran nothing, so it has no proof. */
export interface CachedRun {
  index: number;
  cached: boolean;
  cacheKey: string;
}

export interface StepReceipt {
  status: string;
  reason?: string | null;
  runs: (CachedRun | StepRunProof)[];
}

/** What the node states about a finished pipeline run (core's `PipelineReceipt`). `cluster` is the cluster identity key, hex. */
export interface PipelineReceipt {
  version: number;
  cluster: string;
  app: string;
  run: string;
  pipeline: string;
  release: string;
  pipelineHash: string;
  modules: Record<string, string>;
  inputs: Record<string, FileRef[]>;
  params: Record<string, unknown>;
  state: string;
  startTsMs: number;
  endTsMs: number;
  steps: Record<string, StepReceipt>;
  costSoFar?: string | null;
  /** Each job key a proof names, its job node's attestation (version 2 only). */
  jobAttestations?: Record<string, JobAttestationDoc>;
}

/** A file a job's runner delivered to its app: the delivery's index, the name the runner gave it and the file. */
export interface Delivered {
  index: number;
  name: string;
  file: FileRef;
}

/** What a job used in all, as decimal strings. */
export interface JobUsage {
  fuel: string;
  wallMs: string;
}

/** What the node states about an ended job (core's `JobReceipt`). `cluster` is the cluster identity key, hex. */
export interface JobReceipt {
  version: number;
  cluster: string;
  app: string;
  job: string;
  release: string;
  runner: string;
  state: string;
  reason?: string | null;
  createdTsMs: number;
  /** The submitter as a run's assignment encodes its caller, hex (version 2 only). */
  submitter?: string;
  /** The app's owner every run's assignment names (version 2 only). */
  owner?: string;
  yaml: FileRef;
  inputs: FileRef[];
  modules: Record<string, string>;
  deliveries: Delivered[];
  runs: StepRunProof[];
  usage: JobUsage;
  /** Each job key a proof names, its job node's attestation (version 2 only). */
  jobAttestations?: Record<string, JobAttestationDoc>;
}

/** Every replica of an app, attested: its receipt key by node id, the governance they all attest, and the cluster name every quote bound. */
export interface AttestedCluster {
  keys: Map<number, Uint8Array>;
  governance: Governance;
  cluster: string;
}

type AttestationRoutes = Pick<AppsRoutes, 'attestation'>;

// The receipt's schema, as core's serde types read it: `deny_unknown_fields`, required fields, typed values.
type Check = (value: unknown, path: string) => void;
const fail = (path: string, what: string): never => {
  throw new Error(`the receipt's ${path} ${what}`);
};
const hasOwn = (o: object, k: string) => Object.prototype.hasOwnProperty.call(o, k);
const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const str: Check = (v, p) => typeof v === 'string' || fail(p, 'is not a string');
const bool: Check = (v, p) => typeof v === 'boolean' || fail(p, 'is not a boolean');
const any: Check = () => undefined;
const obj: Check = (v, p) => isObject(v) || fail(p, 'is not an object');
const uint =
  (max: number): Check =>
  (v, p) =>
    (typeof v === 'number' && Number.isInteger(v) && v >= 0 && v <= max) || fail(p, 'is not an unsigned integer in range');
const u32 = uint(0xffffffff);
const u64: Check = (v, p) =>
  (typeof v === 'number' && Number.isInteger(v) && v >= 0 && v < 2 ** 64) || fail(p, 'is not an unsigned integer in range'); // 2^64 itself is not a u64
const list =
  (item: Check): Check =>
  (v, p) => {
    if (!Array.isArray(v)) fail(p, 'is not an array');
    (v as unknown[]).forEach((x, i) => item(x, `${p}[${i}]`));
  };
const map =
  (value: Check): Check =>
  (v, p) => {
    if (!isObject(v)) fail(p, 'is not an object');
    for (const [k, x] of Object.entries(v as Record<string, unknown>)) value(x, `${p}.${k}`);
  };
// `optional` fields are Options (null reads as absent); `defaulted` ones may be absent but never null;
// an `open` struct allows other fields, as a serde type without `deny_unknown_fields`.
const struct =
  (required: Record<string, Check>, optional: Record<string, Check> = {}, defaulted: Record<string, Check> = {}, open = false): Check =>
  (v, p) => {
    if (!isObject(v)) return fail(p, 'is not an object');
    for (const k of Object.keys(v)) {
      if (!open && !hasOwn(required, k) && !hasOwn(optional, k) && !hasOwn(defaulted, k)) fail(`${p}.${k}`, 'is not a known field');
    }
    for (const [k, check] of Object.entries(required)) {
      if (!hasOwn(v, k)) fail(`${p}.${k}`, 'is missing');
      check(v[k], `${p}.${k}`);
    }
    for (const [k, check] of Object.entries(optional)) {
      if (hasOwn(v, k) && v[k] !== null) check(v[k], `${p}.${k}`);
    }
    for (const [k, check] of Object.entries(defaulted)) {
      if (hasOwn(v, k)) check(v[k], `${p}.${k}`);
    }
  };

const fileRef = struct({ id: str, size: u64, sha256: str });
const jobOutput = struct({ id: str, size: u64, sha256: str, segments: list(str) });
const jobAssignment = struct({
  method: str,
  argsSha256: str,
  bundle: str,
  caller: str,
  owner: str,
  startTsMs: str,
  fuel: str,
  memoryMib: u32,
  wallSecs: u32,
  inputs: list(fileRef),
});
const jobEvidence = struct({ resultSha256: str, segments: list(list(str)) }, { log: jobOutput, assignment: jobAssignment }, { message: str, reference: str });
const attestationDoc = struct(
  {
    quote: str,
    transportKey: str,
    appHash: str,
    nonce: str,
    release: struct({ version: str, profile: str }, {}, {}, true),
    cluster: str,
    node: u64,
    mock: bool,
  },
  { receiptKey: str, governance: obj, kms: obj, jobKey: str, clusterIdentity: str },
  {},
  true,
);
const stepRun = struct(
  {
    run: str,
    step: str,
    index: u32,
    outcome: str,
    attempt: u32,
    outputs: list(fileRef),
    usage: struct({ cpuMicros: str, gibMicros: str, fuel: str }),
  },
  { node: u64, jobKey: str, assignmentDigest: str, reportSha256: str, signature: str, job: jobEvidence },
);
const cachedRun = struct({ index: u32, cached: bool, cacheKey: str });
// Core's `RunEntry` is untagged: a cached run first, else a step run proof.
const runEntry: Check = (v, p) => {
  try {
    cachedRun(v, p);
  } catch {
    stepRun(v, p);
  }
};
const pipelineReceipt = struct(
  {
    version: u32,
    cluster: str,
    app: str,
    run: str,
    pipeline: str,
    release: str,
    pipelineHash: str,
    modules: map(str),
    inputs: map(list(fileRef)),
    params: map(any),
    state: str,
    startTsMs: u64,
    endTsMs: u64,
    steps: map(struct({ status: str, runs: list(runEntry) }, { reason: str })),
  },
  { costSoFar: str },
  { jobAttestations: map(attestationDoc) },
);

const jobReceipt = struct(
  {
    version: u32,
    cluster: str,
    app: str,
    job: str,
    release: str,
    runner: str,
    state: str,
    createdTsMs: u64,
    yaml: fileRef,
    inputs: list(fileRef),
    modules: map(str),
    deliveries: list(struct({ index: u32, name: str, file: fileRef })),
    runs: list(stepRun),
    usage: struct({ fuel: str, wallMs: str }),
  },
  { reason: str },
  { jobAttestations: map(attestationDoc), submitter: str, owner: str },
);

/** Hex as core's `hex::decode` reads it (either case), of exactly `bytes` bytes: no trimming, nothing else. */
function strictHex(value: unknown, label: string, bytes: number): Uint8Array {
  if (typeof value !== 'string' || value.length !== bytes * 2 || !/^[0-9a-fA-F]*$/.test(value)) {
    throw new Error(`${label} is not ${bytes} bytes of hex`);
  }
  return fromHex(value, label, bytes);
}

/** A node id: a non-negative safe integer, as a JSON number. */
function nodeId(value: unknown, label: string): number {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) throw new Error(`${label} is not a node id`);
  return value;
}

/**
 * Checks a receipt-key attestation as core's `verify_receipt_key` does: its quote binds the key, the
 * governance and the `cluster` and `node` the caller asked for (never the document's own fields, which
 * nothing signs). Answers the key and the governance rebuilt from its canonical fields.
 */
export async function verifyReceiptKey(
  doc: ReceiptKeyDoc,
  nonce: Uint8Array,
  cluster: string,
  node: number,
  policy: NodePolicy,
): Promise<{ key: Uint8Array; governance: Governance }> {
  if (typeof doc.quote !== 'string') throw new Error('the attestation carries no quote');
  if (!doc.receiptKey) throw new Error('the attestation names no receipt key');
  if (!isObject(doc.governance)) throw new Error('the attestation names no governance');
  const key = strictHex(doc.receiptKey, 'the receipt key', 32);
  const suffix = fromHex(await receiptKeyBinding(key, doc.governance, cluster, node), 'binding', 32);
  await verifyQuoteBinding(doc, nonce, suffix, policy, 'receipt key');
  return { key, governance: JSON.parse(new TextDecoder().decode(governanceCanonical(doc.governance))) as Governance };
}

/**
 * Verifies every replica of `app` (core's `Client::verify_app_cluster`): each one's quote over a fresh
 * nonce, held to `policy`, binding its receipt key, the cluster's governance, and the cluster and node
 * id the entry node names. Any replica error, a node id that differs from the document's, or replicas
 * that attest other governance fails the whole check.
 */
export async function verifyAppCluster(
  client: { apps: AttestationRoutes },
  app: string,
  policy: NodePolicy,
): Promise<AttestedCluster> {
  const nonce = crypto.getRandomValues(new Uint8Array(32));
  const answer: unknown = await client.apps.attestation({ app, nonce: hex(nonce) });
  if (!isObject(answer) || typeof answer.cluster !== 'string' || !Array.isArray(answer.replicas)) {
    throw new Error('the node answered a malformed attestation');
  }
  const cluster = answer.cluster;
  const keys = new Map<number, Uint8Array>();
  let governance: Governance | undefined;
  for (const replica of answer.replicas as unknown[]) {
    if (!isObject(replica)) throw new Error('a replica entry is not an object');
    const node = nodeId(replica.node, 'a replica');
    if (hasOwn(replica, 'error')) throw new Error(`replica ${node} gave no attestation: ${String(replica.error)}`);
    const doc = replica.attestation;
    if (!isObject(doc)) throw new Error(`replica ${node} gave neither an attestation nor an error`);
    if (nodeId(doc.node, `replica ${node}'s document`) !== node) throw new Error(`replica ${node} answered as node ${String(doc.node)}`);
    let attested;
    try {
      attested = await verifyReceiptKey(doc as unknown as ReceiptKeyDoc, nonce, cluster, node, policy);
    } catch (error) {
      throw new Error(`replica ${node}: ${error instanceof Error ? error.message : String(error)}`);
    }
    // verifyReceiptKey answers the governance rebuilt from its canonical bytes, so equal JSON is equal rules.
    if (governance && JSON.stringify(governance) !== JSON.stringify(attested.governance)) {
      throw new Error(`replica ${node} attests other governance`);
    }
    governance = attested.governance;
    keys.set(node, attested.key);
  }
  if (!governance) throw new Error(`no replica of ${app} attested`);
  return { keys, governance, cluster };
}

/** The receipt's canonical JSON (RFC 8785); any finite number is allowed, as core canonicalizes every number as f64. */
const canonicalReceipt = (receipt: unknown) => jcs(receipt as Parameters<typeof jcs>[0], true);

/** The bytes a receipt's signature covers (core's `receipt_message`): the domain, then the canonical JSON. */
export const receiptMessage = (receipt: unknown): Uint8Array => concat(utf8(PIPELINE_RECEIPT_DOMAIN), utf8(canonicalReceipt(receipt)));

/** A copy of `value` (each property read once) that refuses a lone surrogate in any string or key: core's parser refuses them, in signed and unsigned fields alike. */
function withoutLoneSurrogates<T>(value: T): T {
  if (typeof value === 'string') {
    if (LONE_SURROGATE.test(value)) throw new Error('the receipt answer holds a lone surrogate');
    return value;
  }
  if (Array.isArray(value)) return value.map(withoutLoneSurrogates) as T;
  if (isObject(value)) {
    return Object.fromEntries(
      Object.keys(value).map((k) => [withoutLoneSurrogates(k), withoutLoneSurrogates(value[k])]),
    ) as T;
  }
  return value;
}

/** Checks `answer`'s signature by `key` over `domain` and the receipt's canonical JSON; answers that JSON parsed, as signed. */
async function verifiedReceipt(input: ReceiptAnswer, key: Uint8Array, domain: string): Promise<unknown> {
  const answer = withoutLoneSurrogates(input);
  if (!isObject(answer)) throw new Error('the receipt answer is not an object');
  const unknown = Object.keys(answer).find((k) => !['receipt', 'node', 'signature'].includes(k));
  if (unknown !== undefined) throw new Error(`the receipt answer's ${unknown} is not a known field`);
  const signature = strictHex(answer.signature, 'the signature', 64);
  const canonical = canonicalReceipt(answer.receipt);
  const publicKey = await crypto.subtle.importKey('raw', buf(key), { name: 'Ed25519' }, false, ['verify']);
  if (!(await crypto.subtle.verify('Ed25519', publicKey, buf(signature), buf(concat(utf8(domain), utf8(canonical)))))) {
    throw new Error('the receipt is not signed by that key');
  }
  return JSON.parse(canonical);
}

/**
 * Whether `answer` is signed by `key` (core's `verify_pipeline_receipt`). Answers the receipt as parsed
 * from the canonical bytes that were verified, checked against core's receipt schema.
 */
export async function verifyReceiptSignature(answer: ReceiptAnswer, key: Uint8Array): Promise<PipelineReceipt> {
  const receipt = await verifiedReceipt(answer, key, PIPELINE_RECEIPT_DOMAIN);
  pipelineReceipt(receipt, 'receipt');
  return receipt as PipelineReceipt;
}

/** What a caller holds a job receipt to besides its signature: the app and job it is of, and the lowest version (2 unless given). */
export interface JobExpect {
  app: string;
  job: string;
  minVersion?: number;
  /** Skip {@link verifyJobRuns}; only for a caller that checks the runs itself. */
  skipRuns?: boolean;
}

/**
 * {@link verifyReceiptSignature} for a job receipt, under its own domain (core's `verify_signed_job_receipt`):
 * a known version (1 or 2), at least `expect.minVersion` (2 unless given), of `expect.app` and `expect.job`.
 * Checks nothing of the runs: see {@link verifyJobReceipt}.
 */
export async function verifyJobReceiptSignature(answer: ReceiptAnswer, key: Uint8Array, expect: JobExpect): Promise<JobReceipt> {
  const { minVersion = RECEIPT_VERSION_JOBS } = expect;
  if (!Number.isInteger(minVersion) || minVersion < 1) throw new Error('minVersion is not a positive integer');
  const receipt = await verifiedReceipt(answer, key, JOB_RECEIPT_DOMAIN);
  jobReceipt(receipt, 'receipt');
  const r = receipt as JobReceipt;
  if (r.version !== RECEIPT_VERSION_SIGNED && r.version !== RECEIPT_VERSION_JOBS) {
    throw new Error(`version ${r.version} is not a job receipt version`);
  }
  if (r.version < minVersion) throw new Error(`the receipt is version ${r.version}, below the ${minVersion} expected`);
  if (r.app !== expect.app || r.job !== expect.job) {
    throw new Error(`the receipt is of job ${r.job} of app ${r.app}, not job ${expect.job} of app ${expect.app}`);
  }
  return r;
}

/**
 * The one-call check of a job receipt: its signature ({@link verifyJobReceiptSignature}) and every run
 * ({@link verifyJobRuns}). Strict by default: version 2 only. Version 1 is refused at the runs, even at a
 * `minVersion` of 1, since only version 2 carries what each job signed; `skipRuns` skips the run checks
 * and answers no keys, which is the only way to accept version 1 here.
 * Whose key each answered job key is ({@link jobRunAttestation}) is for the caller to verify.
 */
export async function verifyJobReceipt(
  answer: ReceiptAnswer,
  key: Uint8Array,
  expect: JobExpect,
): Promise<{ receipt: JobReceipt; keys: Map<string, number> }> {
  const receipt = await verifyJobReceiptSignature(answer, key, expect);
  const keys = expect.skipRuns ? new Map<string, number>() : await verifyJobRuns(receipt);
  return { receipt, keys };
}

const JOB_REPORT_DOMAIN = 'calimero.compute.report.v1\0';
const JOB_REPORT_LOG_DOMAIN = 'calimero.compute.report.log.v1\0';
const JOB_ASSIGNMENT_DOMAIN = 'calimero.compute.assignment.digest.v1\0';
const JOB_KEY_DOMAIN = 'calimero.tee-attest.job-key.v1';
const JOB_SCRATCH_DOMAIN = 'calimero.tee-attest.job-scratch.v1';
const RECEIPT_VERSION_SIGNED = 1;
const RECEIPT_VERSION_JOBS = 2;
const JOB_FAIL_REASONS = ['fuel', 'memory', 'trap', 'app-error', 'integrity', 'cancelled'];
const LEADER_FAIL_REASONS = ['lost', 'refused', 'timeout', 'quota', 'not-granted', 'too-large'];
/** Leader reasons whose proof may carry the job's signed report of the same reason (a wall-capped attempt). */
const SIGNED_LEADER_REASONS = ['timeout'];
const U64_MAX = 2n ** 64n - 1n;

/** One job report's signed fields, in the order {@link reportMessage} writes them (core's `ReportFields`). */
export interface ReportFields {
  /** SHA-256 of the assignment message the job ran (hex). */
  assignment: string;
  app: string;
  run: string;
  attempt: number;
  /** `null` for a done report, else why it failed. */
  reason: string | null;
  message: string;
  resultSha256: string;
  outputs: JobOutput[];
  /** CPU micros, GiB micros, fuel, as decimal strings. */
  usage: [string, string, string];
  log?: JobOutput | null;
}

const sha256 = async (bytes: Uint8Array) => new Uint8Array(await crypto.subtle.digest('SHA-256', buf(bytes)));

const u32be = (n: number) => {
  const out = new Uint8Array(4);
  new DataView(out.buffer).setUint32(0, n, false);
  return out;
};

const u64be = (n: number | bigint) => {
  const big = BigInt(n);
  if (big < 0n || big > U64_MAX) throw new Error('a number is past 2^64-1');
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, big, false);
  return out;
};

const prefixed = (text: string) => {
  const bytes = utf8(text);
  return concat(u32be(bytes.length), bytes);
};

/** The 32 bytes of a hash spelled as the wire spells it: 64 lowercase hex digits (core's `hash_bytes`). */
function hashBytes(text: unknown): Uint8Array {
  if (typeof text !== 'string' || !/^[0-9a-f]{64}$/.test(text)) throw new Error('a hash is 64 lowercase hex digits');
  return fromHex(text, 'hash', 32);
}

/** A decimal `u64` as the receipt spells usage: its digits without a leading zero. */
function decimal(text: string): bigint {
  if (!/^(0|[1-9][0-9]*)$/.test(text)) throw new Error(`${JSON.stringify(text)} is not a decimal integer`);
  const n = BigInt(text);
  if (n > U64_MAX) throw new Error(`${JSON.stringify(text)} is not a decimal integer`);
  return n;
}

/** A file size as the wire's decimal text reads it (the shortest digits that name the number), so a size past 2^53 hashes as core hashes it. */
const sizeBytes = (size: number) => u64be(BigInt(String(size)));

function outputBytes(o: JobOutput): Uint8Array {
  return concat(hashBytes(o.id), sizeBytes(o.size), hashBytes(o.sha256), u32be(o.segments.length), ...o.segments.map(hashBytes));
}

/**
 * The bytes a job node signs for one report (core's `report_message`): the domain, the assignment digest,
 * the length-prefixed app, run, reason and message, the result's hash, the outputs, the usage, then the
 * log after its own domain; integers big-endian, hashes as their 32 bytes.
 */
export function reportMessage(f: ReportFields): Uint8Array {
  return concat(
    utf8(JOB_REPORT_DOMAIN),
    hashBytes(f.assignment),
    prefixed(f.app),
    prefixed(f.run),
    u32be(f.attempt),
    new Uint8Array([f.reason === null ? 0 : 1]),
    prefixed(f.reason ?? ''),
    prefixed(f.message),
    hashBytes(f.resultSha256),
    u32be(f.outputs.length),
    ...f.outputs.map(outputBytes),
    ...f.usage.map((n) => u64be(decimal(n))),
    ...(f.log ? [utf8(JOB_REPORT_LOG_DOMAIN), outputBytes(f.log)] : []),
  );
}

/**
 * The bytes whose SHA-256 is a job run's assignment digest (core's `job_assignment_message`): the domain,
 * the length-prefixed app and run, the attempt, the length-prefixed method, the hashes as their 32 bytes,
 * the length-prefixed caller bytes and owner, the clock and budget big-endian, then the inputs (id, size,
 * SHA-256) behind their count.
 */
export function jobAssignmentMessage(app: string, run: string, attempt: number, a: JobAssignment): Uint8Array {
  if (!/^([0-9a-f]{2})*$/.test(a.caller)) throw new Error('the caller is not lowercase hex');
  const caller = fromHexUnsized(a.caller, 'caller');
  return concat(
    utf8(JOB_ASSIGNMENT_DOMAIN),
    prefixed(app),
    prefixed(run),
    u32be(attempt),
    prefixed(a.method),
    hashBytes(a.argsSha256),
    hashBytes(a.bundle),
    u32be(caller.length),
    caller,
    prefixed(a.owner),
    u64be(decimal(a.startTsMs)),
    u64be(decimal(a.fuel)),
    u32be(a.memoryMib),
    u32be(a.wallSecs),
    u32be(a.inputs.length),
    ...a.inputs.flatMap((i) => [hashBytes(i.id), sizeBytes(i.size), hashBytes(i.sha256)]),
  );
}

/**
 * What a job-node attestation's quote binds after the nonce (core's `job_key_binding`): both keys, the
 * release and cluster (length-prefixed), the node id, and the cluster identity when there is one. Hex.
 */
export async function jobKeyBinding(
  transportKey: Uint8Array,
  jobKey: Uint8Array,
  release: string,
  cluster: string,
  node: number,
  clusterIdentity?: Uint8Array,
): Promise<string> {
  return hex(
    await sha256(
      concat(utf8(JOB_KEY_DOMAIN), transportKey, jobKey, prefixed(release), prefixed(cluster), u64be(node), clusterIdentity ?? new Uint8Array(0)),
    ),
  );
}

/**
 * What a job-node attestation's quote binds after the nonce when the doc names its `scratch` (core's
 * `job_scratch_binding`): SHA-256 over the domain, the {@link jobKeyBinding} (`inner`, hex), the
 * length-prefixed scratch kind and the SHA-256 of `kms`'s RFC 8785 JSON (`{}` when none). Hex.
 */
export async function jobScratchBinding(inner: string, scratch: string, kms?: Json): Promise<string> {
  const kmsDigest = await sha256(utf8(jcs(kms ?? {})));
  return hex(await sha256(concat(utf8(JOB_SCRATCH_DOMAIN), fromHex(inner, 'binding', 32), prefixed(scratch), kmsDigest)));
}

/** The reason a job signed for `outcome`: `{ reason }` (`null` when done), or `null` for an end only the leader gives. */
function signedReason(outcome: string, reported: boolean): { reason: string | null } | null {
  if (outcome === 'done') return { reason: null };
  if (outcome === 'cancelled') return reported ? { reason: 'cancelled' } : null;
  const bad = () => new Error(`the outcome ${JSON.stringify(outcome)} is not one a run ends with`);
  if (!outcome.startsWith('failed:')) throw bad();
  const reason = outcome.slice('failed:'.length);
  if (JOB_FAIL_REASONS.includes(reason)) return { reason };
  if (!LEADER_FAIL_REASONS.includes(reason)) throw bad();
  return reported && SIGNED_LEADER_REASONS.includes(reason) ? { reason } : null;
}

/**
 * Checks one step run's proof (core's `check_proof`): it is the run the receipt's run, step and index
 * name, and what {@link checkReport} says.
 */
function checkProof(receipt: PipelineReceipt, step: string, p: StepRunProof) {
  const expected = `${receipt.run}.${step}.${p.index}`;
  if (p.run !== expected || p.step !== step) throw new Error(`the proof of ${p.run} is listed as ${expected}`);
  return checkReport(receipt.app, p);
}

/**
 * Checks a proof once it is known to be the run's own (core's `check_report`): either the leader ended it
 * (no report, outputs or usage) or its job node signed a report that says exactly what the proof says (a
 * wall-capped `failed:timeout` may carry its job's signed `timeout` report). Answers the job key and node
 * of a signed one.
 */
async function checkReport(app: string, p: StepRunProof): Promise<{ key: string; node: number } | null> {
  const reported = p.signature != null;
  const signed = signedReason(p.outcome, reported);
  if (!signed) {
    const zero = [p.usage.cpuMicros, p.usage.gibMicros, p.usage.fuel].every((n) => n === '0');
    if (reported || p.reportSha256 != null || p.job != null || p.outputs.length > 0 || !zero) {
      throw new Error(`${p.run} ended ${p.outcome} by the leader, yet names a report, outputs or usage`);
    }
    return null;
  }
  const missing = (what: string) => new Error(`${p.run} ended ${p.outcome} but its proof has no ${what}`);
  if (p.node == null) throw missing('job node');
  if (p.jobKey == null) throw missing('job key');
  if (p.assignmentDigest == null) throw missing('assignment digest');
  if (p.reportSha256 == null) throw missing('report hash');
  if (p.signature == null) throw missing('report signature');
  if (p.job == null) throw missing('job evidence (it ended before receipts carried it)');
  const job = p.job;
  if (job.segments.length !== p.outputs.length) {
    throw new Error(`${p.run}: the job evidence lists segments for ${job.segments.length} outputs, the proof ${p.outputs.length}`);
  }
  const outputs = p.outputs.map((o, i) => ({ id: o.id, size: o.size, sha256: o.sha256, segments: job.segments[i] }));
  let message: Uint8Array;
  try {
    message = reportMessage({
      assignment: p.assignmentDigest,
      app,
      run: p.run,
      attempt: p.attempt,
      reason: signed.reason,
      message: job.message ?? '',
      resultSha256: job.resultSha256,
      outputs,
      usage: [p.usage.cpuMicros, p.usage.gibMicros, p.usage.fuel],
      log: job.log,
    });
  } catch (error) {
    throw new Error(`${p.run}: ${error instanceof Error ? error.message : String(error)}`);
  }
  if (hex(await sha256(message)) !== p.reportSha256) throw new Error(`${p.run}: the report hash is not that of what the proof says`);
  const key = hashBytes(p.jobKey);
  if (!/^[0-9a-fA-F]{128}$/.test(p.signature)) throw new Error(`${p.run}: the report signature is not 64 bytes of hex`);
  if (!(await verifyStrict(key, message, fromHex(p.signature, 'signature', 64)))) {
    throw new Error(`${p.run}: the job key did not sign what the proof says`);
  }
  return { key: p.jobKey, node: p.node };
}

function noteKey(keys: Map<string, number>, proved: { key: string; node: number } | null) {
  if (!proved) return;
  if ((keys.get(proved.key) ?? proved.node) !== proved.node) throw new Error(`job key ${proved.key} is named on two nodes`);
  keys.set(proved.key, proved.node);
}

/**
 * Checks every step run's proof of a version 2 receipt (core's `verify_job_reports`), each step's runs
 * listed once in index order, and answers each job key that signed a report with the node it ran on; a
 * key named on two nodes is refused. Whose key each is (its attestation) is for the caller to verify.
 * What a job signed is proven; the rest (step and run states, cached runs, and the node and key a
 * leader-ended run names) is the signing replica's word.
 */
export async function verifyJobReports(receipt: PipelineReceipt): Promise<Map<string, number>> {
  if (receipt.version !== RECEIPT_VERSION_JOBS) {
    throw new Error(`the receipt is version ${receipt.version}; only version ${RECEIPT_VERSION_JOBS} carries what each job signed`);
  }
  const keys = new Map<string, number>();
  for (const [step, s] of Object.entries(receipt.steps)) {
    for (const [i, entry] of s.runs.entries()) {
      if (entry.index !== i) throw new Error(`step ${step} lists run ${entry.index} where run ${i} belongs`);
      if ('cached' in entry) {
        if (!entry.cached) throw new Error(`step ${step} run ${i} is listed as not cached`);
        continue;
      }
      noteKey(keys, await checkProof(receipt, step, entry));
    }
  }
  return keys;
}

const fileKey = (f: FileRef) => `${f.id}:${f.size}:${f.sha256}`;

/**
 * What a run's job-signed report binds, held to the job (core's `check_assignment`): its assignment
 * evidence hashes to the digest the report names, runs the method and module it was started as for the submitter and owner, and reads only files the
 * receipt names as an input, the yaml or an output of an earlier run. `known` holds those files' keys.
 */
async function checkAssignment(receipt: JobReceipt, known: Set<string>, p: StepRunProof) {
  const a = p.job?.assignment;
  if (!a) throw new Error(`${p.run} has no assignment evidence`);
  let message: Uint8Array;
  try {
    message = jobAssignmentMessage(receipt.app, p.run, p.attempt, a);
  } catch (error) {
    throw new Error(`${p.run}: ${error instanceof Error ? error.message : String(error)}`);
  }
  if (hex(await sha256(message)) !== p.assignmentDigest) {
    throw new Error(`${p.run}: the assignment evidence does not hash to the digest the job signed`);
  }
  const reference = p.job?.reference ?? '';
  const colon = reference.indexOf(':');
  const [module, method] = colon < 0 ? [SELF_MODULE, reference] : [reference.slice(0, colon), reference.slice(colon + 1)];
  const named = colon < 0 || module.includes('@');
  if (!named || method === '' || method !== a.method || !hasOwn(receipt.modules, module) || receipt.modules[module] !== a.bundle) {
    throw new Error(`${p.run} did not run the method and module it was started as`);
  }
  if (a.caller !== (receipt.submitter ?? '') || a.owner !== (receipt.owner ?? '')) {
    throw new Error(`${p.run} ran for a caller or owner the job does not name`);
  }
  const unknown = a.inputs.find((i) => !known.has(fileKey(i)));
  if (unknown) throw new Error(`${p.run} read file ${unknown.id}, which is no input of the job nor output of an earlier run`);
}

const TICK = /^t(0|[1-9][0-9]*)$/;
const STEP = /^s(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/;

/** Where `run` falls in `job`'s start order: `[tick, 0]` for `<job>:t<tick>`, `[tick, index + 1]` for `<job>:s<tick>.<index>`; null for any other spelling. */
function jobRunPosition(job: string, run: string): [number, number] | null {
  if (!run.startsWith(`${job}:`)) return null;
  const rest = run.slice(job.length + 1);
  const m = TICK.exec(rest) ?? STEP.exec(rest);
  if (!m) return null;
  const [tick, slot] = m[2] === undefined ? [Number(m[1]), 0] : [Number(m[1]), Number(m[2]) + 1];
  return tick <= 0xffffffff && slot <= 0xffffffff ? [tick, slot] : null;
}

/**
 * Checks every run of a version 2 job receipt (core's `verify_job_runs`): each is one of the job's own
 * runs, listed once in start order, and carries what its job node signed ({@link checkReport}) over an
 * assignment it ran a pinned module and read only files of the job ({@link checkAssignment}). Answers
 * each job key that signed a report with its node; a key named on two nodes is refused. Whose key each
 * is ({@link jobRunAttestation}) is for the caller to verify.
 */
export async function verifyJobRuns(receipt: JobReceipt): Promise<Map<string, number>> {
  if (receipt.version !== RECEIPT_VERSION_JOBS) {
    throw new Error(`the receipt is version ${receipt.version}; only version ${RECEIPT_VERSION_JOBS} carries what each job signed`);
  }
  const keys = new Map<string, number>();
  let last: [number, number] | undefined;
  const known = new Set([receipt.yaml, ...receipt.inputs].map(fileKey));
  for (const p of receipt.runs) {
    const at = jobRunPosition(receipt.job, p.run);
    if (!at) throw new Error(`${p.run} is no run of job ${receipt.job}`);
    if (last && (last[0] > at[0] || (last[0] === at[0] && last[1] >= at[1]))) throw new Error(`${p.run} is listed out of start order or twice`);
    last = at;
    // A tick has no step and its tick number for index; a step's index is its own.
    const tick = at[1] === 0;
    if (p.index !== (tick ? at[0] : at[1] - 1) || (tick && p.step !== '')) {
      throw new Error(`the proof of ${p.run} names the wrong step or index`);
    }
    const proved = await checkReport(receipt.app, p);
    if (proved) await checkAssignment(receipt, known, p);
    noteKey(keys, proved);
    for (const o of p.outputs) known.add(fileKey(o));
  }
  if (hasOwn(receipt.modules, '')) throw new Error('the receipt pins a module named empty');
  return keys;
}

/** The attestation `docs` hold for job key `key`, if it names that key, node and cluster and the cluster identity `identity`. */
function attestationOf(docs: Record<string, JobAttestationDoc> | undefined, identity: string, cluster: string, key: string, node: number) {
  const doc = docs && hasOwn(docs, key) ? docs[key] : undefined;
  if (!doc) throw new Error('the receipt carries no attestation for it');
  if (doc.jobKey !== key) throw new Error("its attestation is another key's");
  if (doc.node !== node || doc.cluster !== cluster) {
    throw new Error(`it is attested as node ${doc.node} of cluster ${doc.cluster}, not node ${node} of ${cluster}`);
  }
  if (doc.clusterIdentity !== identity) throw new Error('its job node takes work from another cluster identity');
  return doc;
}

/** {@link attestationOf} for a job receipt (core's `job_run_attestation`). */
export const jobRunAttestation = (receipt: JobReceipt, cluster: string, key: string, node: number) =>
  attestationOf(receipt.jobAttestations, receipt.cluster, cluster, key, node);

/**
 * Checks that `receipt` carries the attestation of job key `key`: a job node's quote, under `policy`,
 * binding that key to node `node` of `cluster` taking work from the cluster identity the receipt names.
 */
export async function verifyJobAttestation(
  receipt: Pick<PipelineReceipt, 'cluster' | 'jobAttestations'>,
  cluster: string,
  key: string,
  node: number,
  policy: NodePolicy,
): Promise<void> {
  const doc = attestationOf(receipt.jobAttestations, receipt.cluster, cluster, key, node);
  let nonce: Uint8Array;
  try {
    nonce = hashBytes(doc.nonce);
  } catch {
    throw new Error("its attestation's nonce is not 32 bytes of hex");
  }
  const binding = await jobKeyBinding(
    strictHex(doc.transportKey, 'the transport key', 32),
    fromHex(key, 'the job key', 32),
    doc.release.version,
    doc.cluster,
    doc.node,
    strictHex(doc.clusterIdentity, 'the cluster identity', 32),
  );
  if (doc.scratch != null && typeof doc.scratch !== 'string') throw new Error("its attestation's scratch is not a string");
  const bound = doc.scratch == null ? binding : await jobScratchBinding(binding, doc.scratch, doc.kms ?? undefined);
  await verifyQuoteBinding(doc, nonce, fromHex(bound, 'binding', 32), policy, 'job key');
}

/**
 * Checks that the node that answered holds a receipt key attested under `policy` ({@link verifyAppCluster})
 * and signed `answer` with it, that the receipt is for `app` and `run`, that every job report it names is
 * signed by its job key ({@link verifyJobReports}), and that each such key is a job node's of the attested
 * cluster and the receipt's cluster identity, under `policy`. A version 1 receipt is refused. Answers the receipt.
 */
export async function verifyPipelineReceipt(
  client: { apps: AttestationRoutes },
  app: string,
  run: string,
  answer: ReceiptAnswer,
  policy: NodePolicy,
): Promise<PipelineReceipt> {
  const { keys, cluster } = await verifyAppCluster(client, app, policy);
  answer = withoutLoneSurrogates(answer);
  if (!isObject(answer)) throw new Error('the receipt answer is not an object');
  const node = nodeId(answer.node, 'the receipt answer');
  const key = keys.get(node);
  if (!key) throw new Error(`node ${node} is not an attested replica of ${app}`);
  const receipt = await verifyReceiptSignature(answer, key);
  if (receipt.app !== app) throw new Error(`the receipt is for app ${receipt.app}, not ${app}`);
  if (receipt.run !== run) throw new Error(`the receipt is for run ${receipt.run}, not ${run}`);
  for (const [jobKey, jobNode] of await verifyJobReports(receipt)) {
    try {
      await verifyJobAttestation(receipt, cluster, jobKey, jobNode, policy);
    } catch (error) {
      throw new Error(`job key ${jobKey}: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  return receipt;
}
