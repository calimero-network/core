/**
 * The recovery disk's files, as their holder's device handles them.
 *
 * A Calimero node (`merod --recovery-dir`) writes each app's backup sealed to
 * the public key of whoever upgrades the app: the operator, or the app's
 * organization or owner account. Only that key's private half opens a file,
 * and it never reaches a node. The device:
 *
 * 1. makes the key pair ({@link newBackupKeyPair}) and registers the public
 *    half (`POST /orgs/{org}/backup-key` or `/auth/backup-key`, with a passkey);
 * 2. after a loss, gets the files' headers (`GET /ops/recovery-files`, through
 *    the operator), checks each with {@link verifyRecoveryHeader} and opens
 *    each one's data key with {@link openDataKey};
 * 3. sends those keys straight to the node, over the attested sealed channel
 *    (`POST /recover/holder`, {@link holderRecoveryBody}).
 *
 * The format is core's `calimero_client::recovery`: HPKE (RFC 9180) base mode,
 * HKDF-SHA256, AES-256-GCM. Format 1 seals to an X25519 key with
 * DHKEM(X25519, HKDF-SHA256), `info` {@link HPKE_INFO}, `aad` {@link HPKE_AAD};
 * format 2 to an X-Wing key (X25519 + ML-KEM-768, `kem_id` 0x647a,
 * `@noble/post-quantum`'s `ml_kem768_x25519`), `info` {@link HPKE_INFO_V2},
 * `aad` {@link HPKE_AAD_V2}, header `kem: "x-wing"`. The header is JSON signed
 * by the node's Ed25519 receipt key over its format's signing label
 * ({@link SIGNING_LABEL}, {@link SIGNING_LABEL_V2}) and its bytes. Format 3
 * seals as format 2 and is signed by the receipt key's hybrid
 * `ed25519+ml-dsa-65` form ({@link SIGNING_LABEL_V3}), which the header names
 * (`signingKeyHybrid`) and its attestation binds (`receipt-key.v4`). The tests
 * open what core sealed, in all three formats. {@link verifyRecoveryAttestation} checks, as
 * core's `verify_attestation` does, that the signing key is an attested node's
 * receipt key: give it the quote verifier the client trusts nodes with.
 */

import { ml_kem768_x25519 } from '@noble/post-quantum/hybrid.js';

import { HYBRID_PUBLIC_KEY_BYTES, HYBRID_SIGNATURE_BYTES, verifyHybrid } from '../crypto/hybrid-signature.js';
import { concat, fromHex, hex } from '../crypto/internal.js';
import { dh, x25519KeyPair } from '../sealed/noise.js';
import type { Governance } from '../client/approvals.js';
import type { VerifyTransportQuote } from '../sealed/sealed.js';

/** The newest format this release reads. */
export const RECOVERY_FORMAT = 3;
/** The format of a file sealed to an X25519 key. */
export const FORMAT_X25519 = 1;
/** The format of a file sealed to an X-Wing key. */
export const FORMAT_X_WING = 2;
/** The format of a file sealed as format 2 and signed by the hybrid receipt key. */
export const FORMAT_HYBRID = 3;
export const SIGNING_LABEL = new TextEncoder().encode('calimero.recovery-backup.v1\0');
export const SIGNING_LABEL_V2 = new TextEncoder().encode('calimero.recovery-backup.v2\0');
export const SIGNING_LABEL_V3 = new TextEncoder().encode('calimero.recovery-backup.v3\0');
export const HPKE_INFO = new TextEncoder().encode('calimero.recovery-backup.v1');
export const HPKE_AAD = new TextEncoder().encode('calimero.recovery-backup.key.v1');
export const HPKE_INFO_V2 = new TextEncoder().encode('calimero.recovery-backup.v2');
export const HPKE_AAD_V2 = new TextEncoder().encode('calimero.recovery-backup.key.v2');
/** A format-2 or format-3 header's `kem`. */
export const KEM_X_WING = 'x-wing';
/** X-Wing's HPKE `kem_id` (draft-connolly-cfrg-xwing-kem, "Use in HPKE"). */
export const X_WING_KEM_ID = 0x647a;

/** Which kind of backup key to make: `x-wing` (the default; its files are format 2) or `x25519` (format 1). */
export type BackupKeyKind = 'x-wing' | 'x25519';

const KEM_ID = 0x0020; // DHKEM(X25519, HKDF-SHA256)
const KDF_ID = 0x0001; // HKDF-SHA256
const AEAD_ID = 0x0002; // AES-256-GCM
const MODE_BASE = 0x00;
const X_WING_PUBLIC_KEY_BYTES = 1216;
const X_WING_CIPHERTEXT_BYTES = 1120;

const utf8 = (s: string) => new TextEncoder().encode(s);
const i2osp2 = (n: number) => new Uint8Array([(n >> 8) & 0xff, n & 0xff]);
const KEM_SUITE = concat(utf8('KEM'), i2osp2(KEM_ID));
const hpkeSuite = (kemId: number) => concat(utf8('HPKE'), i2osp2(kemId), i2osp2(KDF_ID), i2osp2(AEAD_ID));

/** Who holds a backup key: `{ kind: 'operator' }`, `{ kind: 'org', id }`, `{ kind: 'account', id }`. */
export type BackupHolder = { kind: 'operator' } | { kind: 'org'; id: string } | { kind: 'account'; id: string };

/** What a recovery file's header says (core's `recovery::Header`). */
export interface RecoveryHeader {
  format: number;
  kind: 'app' | 'holder' | 'system' | 'code';
  holder: BackupHolder;
  cluster: string;
  app?: string;
  org?: string;
  hash?: string;
  group: number;
  index: number;
  writtenAt: number;
  merod: string;
  release: string;
  node: number;
  recipient: string;
  enc: string;
  wrappedKey: string;
  /** `x-wing` in formats 2 and 3; absent in format 1. */
  kem?: string;
  size: number;
  sha256: string;
  bodyBytes: number;
  bodySha256: string;
  signingKey: string;
  /** In format 3, the receipt key's hybrid form (hex), whose Ed25519 half is `signingKey`. */
  signingKeyHybrid?: string;
  attestation: unknown;
}

/** A listed file as `GET /ops/recovery-files` answers it. */
export interface ListedRecoveryFile {
  name: string;
  /** The header as signed (JSON text). */
  header: string;
  /** The node's signature, hex: Ed25519's 64 bytes, or in format 3 the hybrid one's 3373. */
  signature: string;
}

/** `operator`, `org:<id>` or `account:<id>`: how routes name a holder. */
export function holderKey(holder: BackupHolder): string {
  return holder.kind === 'operator' ? 'operator' : `${holder.kind}:${holder.id}`;
}

/**
 * A new backup key pair: keep `secret` (32 raw bytes: an X-Wing key's seed,
 * or an X25519 private key) off every node, offline; register `publicKey`
 * (2432 hex for X-Wing, 64 for X25519). X-Wing unless `kind` says otherwise.
 */
export async function newBackupKeyPair(
  kind: BackupKeyKind = 'x-wing',
): Promise<{ secret: Uint8Array; publicKey: string }> {
  const secret = crypto.getRandomValues(new Uint8Array(32));
  return { secret, publicKey: await backupPublicKey(secret, kind) };
}

/** The public key (hex) of a backup key's secret of `kind`. */
export async function backupPublicKey(secret: Uint8Array, kind: BackupKeyKind): Promise<string> {
  if (secret.length !== 32) throw new Error('a backup key secret is 32 bytes');
  if (kind === 'x-wing') return hex(ml_kem768_x25519.getPublicKey(secret));
  if (kind === 'x25519') return hex((await x25519KeyPair(secret)).publicKey);
  throw new Error(`a backup key is x-wing or x25519, not ${String(kind)}`);
}

/**
 * Check a header against the node's signature and read it. Refuses a format
 * newer than this release reads, a KEM that is not its format's, and a
 * signature that does not hold (in format 3, either half of the hybrid key the
 * header names).
 */
export async function verifyRecoveryHeader(file: Pick<ListedRecoveryFile, 'header' | 'signature'>): Promise<RecoveryHeader> {
  const bytes = utf8(file.header);
  const header = JSON.parse(file.header) as RecoveryHeader;
  if (typeof header.format !== 'number' || header.format > RECOVERY_FORMAT || header.format < FORMAT_X25519) {
    throw new Error(`recovery file format ${header.format} is not one this release reads (${RECOVERY_FORMAT})`);
  }
  const kemFits = header.format === FORMAT_X25519 ? header.kem === undefined : header.kem === KEM_X_WING;
  if (!kemFits) throw new Error(`recovery file format ${header.format} does not seal with KEM ${String(header.kem)}`);
  if (header.format === FORMAT_HYBRID) {
    if (typeof header.signingKeyHybrid !== 'string') throw new Error('a format-3 header names no hybrid signing key');
    const hybridKey = fromHex(header.signingKeyHybrid, 'hybrid signing key', HYBRID_PUBLIC_KEY_BYTES);
    if (hex(hybridKey.subarray(0, 32)) !== header.signingKey) {
      throw new Error("the hybrid signing key's Ed25519 half is not the signing key");
    }
    const signature = fromHex(file.signature, 'signature', HYBRID_SIGNATURE_BYTES);
    if (!(await verifyHybrid(hybridKey, concat(SIGNING_LABEL_V3, bytes), signature))) {
      throw new Error("the node's signature over the header does not hold");
    }
    return header;
  }
  if (header.signingKeyHybrid !== undefined) {
    throw new Error(`a format-${header.format} header names a hybrid signing key, which only format 3 has`);
  }
  const key = await crypto.subtle.importKey(
    'raw',
    fromHex(header.signingKey, 'signing key', 32),
    { name: 'Ed25519' },
    false,
    ['verify'],
  );
  const label = header.format === FORMAT_X_WING ? SIGNING_LABEL_V2 : SIGNING_LABEL;
  const ok = await crypto.subtle.verify(
    'Ed25519',
    key,
    fromHex(file.signature, 'signature', 64),
    concat(label, bytes),
  );
  if (!ok) throw new Error("the node's signature over the header does not hold");
  return header;
}

async function hmac(key: Uint8Array, data: Uint8Array): Promise<Uint8Array> {
  const raw = key.length === 0 ? new Uint8Array(32) : key;
  const k = await crypto.subtle.importKey('raw', raw, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  return new Uint8Array(await crypto.subtle.sign('HMAC', k, data));
}

async function expand(prk: Uint8Array, info: Uint8Array, length: number): Promise<Uint8Array> {
  const out = new Uint8Array(length);
  let previous = new Uint8Array(0);
  for (let i = 1, offset = 0; offset < length; i += 1) {
    previous = await hmac(prk, concat(previous, info, new Uint8Array([i])));
    out.set(previous.subarray(0, Math.min(previous.length, length - offset)), offset);
    offset += previous.length;
  }
  return out;
}

const labeledExtract = (suite: Uint8Array, salt: Uint8Array, label: string, ikm: Uint8Array) =>
  hmac(salt, concat(utf8('HPKE-v1'), suite, utf8(label), ikm));

const labeledExpand = (suite: Uint8Array, prk: Uint8Array, label: string, info: Uint8Array, length: number) =>
  expand(prk, concat(i2osp2(length), utf8('HPKE-v1'), suite, utf8(label), info), length);

/** HPKE base mode's `Open` of the one message sealed under `shared` (sequence 0, AES-256-GCM). */
async function openBase(
  suite: Uint8Array,
  shared: Uint8Array,
  info: Uint8Array,
  aad: Uint8Array,
  wrapped: Uint8Array,
): Promise<Uint8Array> {
  const empty = new Uint8Array(0);
  const pskIdHash = await labeledExtract(suite, empty, 'psk_id_hash', empty);
  const infoHash = await labeledExtract(suite, empty, 'info_hash', info);
  const context = concat(new Uint8Array([MODE_BASE]), pskIdHash, infoHash);
  const schedule = await labeledExtract(suite, shared, 'secret', empty);
  const key = await labeledExpand(suite, schedule, 'key', context, 32);
  const nonce = await labeledExpand(suite, schedule, 'base_nonce', context, 12);
  const aes = await crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['decrypt']);
  let plain: Uint8Array;
  try {
    plain = new Uint8Array(await crypto.subtle.decrypt({ name: 'AES-GCM', iv: nonce, additionalData: aad }, aes, wrapped));
  } catch {
    throw new Error('this key does not open the file');
  }
  if (plain.length !== 32) throw new Error('the data key is not 32 bytes');
  return plain;
}

/**
 * Open a file's data key (32 bytes) with the holder's secret (the X25519
 * private key in format 1, the X-Wing seed in formats 2 and 3): HPKE base mode.
 */
export async function openDataKey(header: RecoveryHeader, secret: Uint8Array): Promise<Uint8Array> {
  const wrapped = fromHex(header.wrappedKey, 'wrapped key', 48);
  if ((header.format === FORMAT_X_WING || header.format === FORMAT_HYBRID) && header.kem === KEM_X_WING) {
    const recipient = fromHex(header.recipient, 'recipient', X_WING_PUBLIC_KEY_BYTES);
    if ((await backupPublicKey(secret, 'x-wing')) !== hex(recipient)) {
      throw new Error('this key is not the one the file was sealed to');
    }
    const enc = fromHex(header.enc, 'encapsulated key', X_WING_CIPHERTEXT_BYTES);
    let shared: Uint8Array;
    try {
      shared = ml_kem768_x25519.decapsulate(enc, secret);
    } catch {
      throw new Error('this key does not open the file');
    }
    return openBase(hpkeSuite(X_WING_KEM_ID), shared, HPKE_INFO_V2, HPKE_AAD_V2, wrapped);
  }
  if (header.format !== FORMAT_X25519 || header.kem !== undefined) {
    throw new Error(`recovery file format ${header.format} is not one this release reads`);
  }
  const recipient = await x25519KeyPair(secret);
  if (hex(recipient.publicKey) !== header.recipient) {
    throw new Error('this key is not the one the file was sealed to');
  }
  const enc = fromHex(header.enc, 'encapsulated key', 32);
  const dhValue = await dh(recipient.privateKey, enc);
  const prk = await labeledExtract(KEM_SUITE, new Uint8Array(0), 'eae_prk', dhValue);
  const shared = await labeledExpand(KEM_SUITE, prk, 'shared_secret', concat(enc, recipient.publicKey), 32);
  return openBase(hpkeSuite(KEM_ID), shared, HPKE_INFO, HPKE_AAD, wrapped);
}

/** `{ file, key }`: a file and its opened data key, as the recovery routes take them. */
export interface OpenedRecoveryFile {
  file: string;
  key: string;
}

/**
 * The body of `POST /recover/holder` from a holder's listed files: the newest
 * `holder` file, the newest file of each app in `apps` (all of them when
 * absent) and every code file, each checked and opened with `secret`; with
 * `verifyQuote`, each one's attestation too ({@link verifyRecoveryAttestation}).
 */
export async function holderRecoveryBody(
  holder: BackupHolder,
  files: ListedRecoveryFile[],
  secret: Uint8Array,
  options: { apps?: string[]; verifyQuote?: VerifyTransportQuote } = {},
): Promise<{ holder: string; slice: OpenedRecoveryFile; apps: OpenedRecoveryFile[]; code: OpenedRecoveryFile[] }> {
  const checked: { name: string; header: RecoveryHeader }[] = [];
  for (const f of [...files].sort((a, b) => a.name.localeCompare(b.name))) {
    const header = await verifyRecoveryHeader(f);
    if (options.verifyQuote) await verifyRecoveryAttestation(header, options.verifyQuote);
    if (holderKey(header.holder) !== holderKey(holder)) {
      throw new Error(`${f.name} is ${holderKey(header.holder)}'s, not ${holderKey(holder)}'s`);
    }
    checked.push({ name: f.name, header });
  }
  const open = async (c: { name: string; header: RecoveryHeader }) => ({
    file: c.name,
    key: hex(await openDataKey(c.header, secret)),
  });
  const slice = checked.filter((c) => c.header.kind === 'holder').pop();
  if (!slice) throw new Error(`no holder file of ${holderKey(holder)}`);
  const newestByApp = new Map<string, { name: string; header: RecoveryHeader }>();
  for (const c of checked) {
    if (c.header.kind === 'app' && c.header.app && (!options.apps || options.apps.includes(c.header.app))) {
      newestByApp.set(c.header.app, c);
    }
  }
  return {
    holder: holderKey(holder),
    slice: await open(slice),
    apps: await Promise.all([...newestByApp.values()].map(open)),
    code: await Promise.all(checked.filter((c) => c.header.kind === 'code').map(open)),
  };
}

async function sha256(data: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest('SHA-256', data));
}

/** The nonce a node's recovery attestation binds (core's `recovery::attestation_nonce`), hex. */
export async function recoveryAttestationNonce(cluster: string, node: number): Promise<string> {
  const name = utf8(cluster);
  const len = new Uint8Array(4);
  new DataView(len.buffer).setUint32(0, name.length, false);
  const id = new Uint8Array(8);
  new DataView(id.buffer).setBigUint64(0, BigInt(node), false);
  return hex(await sha256(concat(utf8('calimero.recovery-backup.attest.v1\0'), len, name, id)));
}

const one = <T extends string>(value: unknown, allowed: readonly T[], label: string, fallback?: T): T => {
  if (value === undefined && fallback) return fallback;
  if (!allowed.includes(value as T)) throw new Error(`the governance's ${label} is not one of ${allowed.join(', ')}`);
  return value as T;
};

/** The bytes a quote binds: the JSON, fields in declaration order, the later ones only when not their default (core's `Governance::canonical`). */
export function governanceCanonical(g: Governance): Uint8Array {
  const out: Record<string, string> = {
    releases: one(g.releases, ['owner', 'operator'], 'releases'),
    appUpgrades: one(g.appUpgrades, ['owner', 'operator'], 'appUpgrades'),
    outbound: one(g.outbound, ['owner', 'operator'], 'outbound'),
  };
  const deployments = one(g.deployments, ['open', 'granted'], 'deployments', 'open');
  if (deployments !== 'open') out.deployments = deployments;
  const deployers = one(g.deployers, ['operator', 'owner'], 'deployers', 'operator');
  if (deployers !== 'operator') out.deployers = deployers;
  const signUp = one(g.signUp, ['open', 'invite', 'closed'], 'signUp', 'open');
  if (signUp !== 'open') out.signUp = signUp;
  return utf8(JSON.stringify(out));
}

/**
 * What a receipt-key quote binds after its nonce (core's `receipt_key_binding`,
 * `receipt-key.v3`), hex: the key, the cluster's governance as the node
 * serialized it, and the cluster (u32-BE length-prefixed) and node id (u64 BE),
 * so one node's quote never stands for another node's or another cluster's.
 */
export async function receiptKeyBinding(
  receiptKey: Uint8Array,
  governance: Governance,
  cluster: string,
  node: number,
): Promise<string> {
  const g = await sha256(governanceCanonical(governance));
  const name = utf8(cluster);
  const len = new Uint8Array(4);
  new DataView(len.buffer).setUint32(0, name.length, false);
  const id = new Uint8Array(8);
  new DataView(id.buffer).setBigUint64(0, BigInt(node), false);
  return hex(await sha256(concat(utf8('calimero.tee-attest.receipt-key.v3'), receiptKey, g, len, name, id)));
}

/**
 * What a hybrid receipt-key attestation's quote binds after the nonce (core's
 * `hybrid_receipt_key_binding`): {@link receiptKeyBinding}'s fields with the whole hybrid key
 * (Ed25519 32 bytes, then ML-DSA-65 1952) in place of the Ed25519 key, under `receipt-key.v4`.
 */
export async function hybridReceiptKeyBinding(
  hybridKey: Uint8Array,
  governance: Governance,
  cluster: string,
  node: number,
): Promise<string> {
  const g = await sha256(governanceCanonical(governance));
  const name = utf8(cluster);
  const len = new Uint8Array(4);
  new DataView(len.buffer).setUint32(0, name.length, false);
  const id = new Uint8Array(8);
  new DataView(id.buffer).setBigUint64(0, BigInt(node), false);
  return hex(await sha256(concat(utf8('calimero.tee-attest.receipt-key.v4'), hybridKey, g, len, name, id)));
}

interface ReceiptAttestation {
  quote: string;
  nonce: string;
  cluster: string;
  node: number;
  receiptKey?: string;
  receiptKeyHybrid?: string;
  governance?: Governance;
}

/**
 * Check that the key that signed `header` is a node's receipt key, attested
 * (`purpose=receipts`) by a quote `verifyQuote` accepts: attested hardware
 * wrote the file; in format 3, that the quote binds the hybrid key that
 * signed it (`receipt-key.v4`). Rejects with the reason.
 */
export async function verifyRecoveryAttestation(
  header: RecoveryHeader,
  verifyQuote: VerifyTransportQuote,
): Promise<void> {
  const doc = header.attestation as ReceiptAttestation | null;
  if (!doc || typeof doc.quote !== 'string') throw new Error('the file carries no attestation');
  if (doc.cluster !== header.cluster || doc.node !== header.node) {
    throw new Error("the attestation is another node's");
  }
  if (doc.receiptKey !== header.signingKey) {
    throw new Error('the attested key is not the one that signed the file');
  }
  const nonce = await recoveryAttestationNonce(header.cluster, header.node);
  if (doc.nonce !== nonce) throw new Error('the attestation is not over the recovery nonce');
  if (!doc.governance) throw new Error('the attestation names no governance');
  let reportDataSuffix: string;
  if (header.format === FORMAT_HYBRID) {
    if (typeof header.signingKeyHybrid !== 'string' || doc.receiptKeyHybrid !== header.signingKeyHybrid) {
      throw new Error('the attestation does not bind the hybrid key that signed the file');
    }
    reportDataSuffix = await hybridReceiptKeyBinding(
      fromHex(header.signingKeyHybrid, 'hybrid signing key', HYBRID_PUBLIC_KEY_BYTES),
      doc.governance,
      header.cluster,
      header.node,
    );
  } else {
    reportDataSuffix = await receiptKeyBinding(
      fromHex(header.signingKey, 'signing key', 32),
      doc.governance,
      header.cluster,
      header.node,
    );
  }
  const ok = await verifyQuote({ quoteB64: doc.quote, nonce, reportDataSuffix });
  if (!ok) throw new Error('the quote was not accepted');
}
