import { ml_kem768_x25519 } from '@noble/post-quantum/hybrid.js';
import { describe, expect, it } from 'vitest';

import type { Governance } from '../client/approvals.js';
import { hex } from '../crypto/internal.js';
import {
  backupPublicKey,
  holderRecoveryBody,
  hybridReceiptKeyBinding,
  newBackupKeyPair,
  openDataKey,
  recoveryAttestationNonce,
  verifyRecoveryAttestation,
  verifyRecoveryHeader,
} from './backup-files.js';
import binding from './rust-binding.json';
import fixture from './rust-fixture.json';
import fixtureV2 from './rust-fixture-v2.json';
import fixtureV3 from './rust-fixture-v3.json';
import xWingVectors from './x-wing-vectors.json';

const fromHexStr = (s: string) => new Uint8Array(s.match(/../g)!.map((b) => parseInt(b, 16)));

// Core's format-1 vector (HPKE to an X25519 key, signed under the v1 label),
// kept as an input this release refuses.
describe('format 1 recovery files sealed to an X25519 key', () => {
  it('are refused, before any key is tried', async () => {
    await expect(verifyRecoveryHeader(fixture)).rejects.toThrow(/format 1 .*X25519.* not read/);
    const header = JSON.parse(fixture.header);
    await expect(openDataKey(header, fromHexStr(fixture.secret))).rejects.toThrow(/format 1/);
    const listed = [{ name: 'app-app-1.0.0.rbak', header: fixture.header, signature: fixture.signature }];
    await expect(
      holderRecoveryBody({ kind: 'org', id: 'org-1' }, listed, fromHexStr(fixture.secret)),
    ).rejects.toThrow(/format 1/);
  });
});

// Format 2, made by core's `calimero_client::recovery` from fixed inputs (the
// X-Wing seed, encapsulation randomness and data key): the interop vector.
describe('format 2 recovery files sealed to an X-Wing key', () => {
  it('checks the header under the v2 label and opens the data key with the X-Wing seed', async () => {
    const header = await verifyRecoveryHeader(fixtureV2);
    expect(header.format).toBe(2);
    expect(header.kem).toBe('x-wing');
    expect(header.enc.length).toBe(2240);
    const key = await openDataKey(header, fromHexStr(fixtureV2.secret));
    expect(hex(key)).toBe(fixtureV2.dataKey);
  });

  it('derives the X-Wing public key core derives, and makes X-Wing pairs', async () => {
    expect(await backupPublicKey(fromHexStr(fixtureV2.secret))).toBe(fixtureV2.public);
    const pair = await newBackupKeyPair();
    expect(pair.publicKey.length).toBe(2432);
    expect(await backupPublicKey(pair.secret)).toBe(pair.publicKey);
  });

  it('builds the holder recovery body only from that holder files', async () => {
    const listed = [{ name: 'app-app-1.0.0.rbak', header: fixtureV2.header, signature: fixtureV2.signature }];
    const holder = JSON.parse(fixtureV2.header).holder;
    await expect(holderRecoveryBody(holder, listed, fromHexStr(fixtureV2.secret))).rejects.toThrow(/no holder file/);
    await expect(
      holderRecoveryBody({ kind: 'org', id: 'other' }, listed, fromHexStr(fixtureV2.secret)),
    ).rejects.toThrow(/not org:other/);
  });

  it('refuses a header that is not the one signed', async () => {
    const changed = fixtureV2.header.replace('"format":2', '"format":2 ');
    await expect(verifyRecoveryHeader({ ...fixtureV2, header: changed })).rejects.toThrow(/signature/);
  });

  it('refuses another key, a header without its KEM and a header signed under the v1 label', async () => {
    const header = await verifyRecoveryHeader(fixtureV2);
    const { secret } = await newBackupKeyPair();
    await expect(openDataKey(header, secret)).rejects.toThrow(/not the one/);
    const noKem = fixtureV2.header.replace(',"kem":"x-wing"', '');
    await expect(verifyRecoveryHeader({ ...fixtureV2, header: noKem })).rejects.toThrow(/KEM/);
    // The format-1 fixture's header claimed as format 2: its signature is under the v1 label.
    const asV2 = fixture.header.replace('"format":1', '"format":2').replace('"attestation":null', '"attestation":null,"kem":"x-wing"');
    await expect(verifyRecoveryHeader({ ...fixture, header: asV2 })).rejects.toThrow(/signature/);
    // A format-2 header that names no KEM, or another one, is refused whatever it holds.
    const x25519 = fixtureV2.header.replace('"kem":"x-wing"', '"kem":"x25519"');
    await expect(verifyRecoveryHeader({ ...fixtureV2, header: x25519 })).rejects.toThrow(/KEM/);
  });

  it('agrees with the X-Wing draft vectors', () => {
    for (const v of xWingVectors) {
      expect(hex(ml_kem768_x25519.getPublicKey(fromHexStr(v.seed)))).toBe(v.pk);
      const { cipherText, sharedSecret } = ml_kem768_x25519.encapsulate(fromHexStr(v.pk), fromHexStr(v.eseed));
      expect(hex(cipherText)).toBe(v.ct);
      expect(hex(sharedSecret)).toBe(v.ss);
      expect(hex(ml_kem768_x25519.decapsulate(fromHexStr(v.ct), fromHexStr(v.sk)))).toBe(v.ss);
    }
  });
});

// Core's format-3 vector: the format-2 file's header with the node key's
// hybrid form (`signingKeyHybrid`), signed by both halves under the v3 label.
describe('format 3 recovery files signed by the hybrid receipt key', () => {
  it('checks both halves of the signature and opens the data key with the X-Wing seed', async () => {
    const header = await verifyRecoveryHeader(fixtureV3);
    expect(header.format).toBe(3);
    expect(header.kem).toBe('x-wing');
    expect(header.signingKeyHybrid?.slice(0, 64)).toBe(header.signingKey);
    const key = await openDataKey(header, fromHexStr(fixtureV3.secret));
    expect(hex(key)).toBe(fixtureV3.dataKey);
  });

  it('refuses a spoiled half, the Ed25519 half alone, and a header without its hybrid key', async () => {
    const sig = fixtureV3.signature;
    const flip = (at: number) => sig.slice(0, at) + (sig[at] === '0' ? '1' : '0') + sig.slice(at + 1);
    for (const at of [0, 128, sig.length - 1]) {
      await expect(verifyRecoveryHeader({ ...fixtureV3, signature: flip(at) })).rejects.toThrow(/signature/);
    }
    await expect(verifyRecoveryHeader({ ...fixtureV3, signature: sig.slice(0, 128) })).rejects.toThrow();
    const noHybrid = fixtureV3.header.replace(/,"signingKeyHybrid":"[0-9a-f]+"/, '');
    await expect(verifyRecoveryHeader({ ...fixtureV3, header: noHybrid })).rejects.toThrow(/hybrid signing key/);
    // Claimed as format 2, the header names a key only format 3 has.
    const asV2 = fixtureV3.header.replace('"format":3', '"format":2');
    await expect(verifyRecoveryHeader({ ...fixtureV3, header: asV2 })).rejects.toThrow(/only format 3/);
  });

  it('asks the quote verifier for the hybrid binding, and refuses an attestation of another key', async () => {
    const header = await verifyRecoveryHeader(fixtureV3);
    const governance = binding.governance as Governance;
    const nonce = await recoveryAttestationNonce(header.cluster, header.node);
    const attestation = {
      quote: 'cXVvdGU=',
      nonce,
      cluster: header.cluster,
      node: header.node,
      receiptKey: header.signingKey,
      receiptKeyHybrid: header.signingKeyHybrid,
      governance,
    };
    const asked: unknown[] = [];
    const verifyQuote = async (args: unknown) => {
      asked.push(args);
      return true;
    };
    await verifyRecoveryAttestation({ ...header, attestation }, verifyQuote);
    const suffix = await hybridReceiptKeyBinding(fromHexStr(header.signingKeyHybrid!), governance, header.cluster, header.node);
    expect(asked).toEqual([{ quoteB64: 'cXVvdGU=', nonce, reportDataSuffix: suffix }]);
    const { receiptKeyHybrid: _h, ...ed25519Only } = attestation;
    await expect(verifyRecoveryAttestation({ ...header, attestation: ed25519Only }, verifyQuote)).rejects.toThrow(
      'names no hybrid receipt key',
    );
    // Its Ed25519 half the signing key, its ML-DSA half another: not the key that signed.
    const signed = header.signingKeyHybrid!;
    const otherMlDsa = signed.slice(0, -1) + (signed.endsWith('0') ? '1' : '0');
    await expect(
      verifyRecoveryAttestation({ ...header, attestation: { ...attestation, receiptKeyHybrid: otherMlDsa } }, verifyQuote),
    ).rejects.toThrow('does not bind the hybrid key that signed the file');
  });
});

// Core's `attestation_nonce` and `hybrid_receipt_key_binding` (`receipt-key.v4`) of the
// fixture's hybrid signing key under the default governance, for its cluster and node
// (the same bytes as mero-py's `recovery-binding-rust.json`, which a Rust test holds to core's).
describe('a recovery file attestation', () => {
  it('binds the nonce and the hybrid receipt key as core does', async () => {
    expect(await recoveryAttestationNonce(binding.cluster, binding.node)).toBe(binding.nonce);
    const key = fromHexStr(binding.signingKeyHybrid);
    expect(await hybridReceiptKeyBinding(key, binding.governance as Governance, binding.cluster, binding.node)).toBe(
      binding.binding,
    );
    // Another node's quote binds other bytes.
    expect(
      await hybridReceiptKeyBinding(key, binding.governance as Governance, binding.cluster, binding.node + 1),
    ).not.toBe(binding.binding);
  });

  it('asks the quote verifier for that nonce and the hybrid binding of a format-2 file, and refuses another key', async () => {
    const header = await verifyRecoveryHeader(fixtureV2);
    const attested = {
      ...header,
      cluster: binding.cluster,
      node: binding.node,
      signingKey: binding.signingKey,
      attestation: {
        quote: 'cXVvdGU=',
        nonce: binding.nonce,
        cluster: binding.cluster,
        node: binding.node,
        receiptKey: binding.signingKey,
        receiptKeyHybrid: binding.signingKeyHybrid,
        governance: binding.governance as Governance,
      },
    };
    const asked: unknown[] = [];
    const verifyQuote = async (args: unknown) => {
      asked.push(args);
      return true;
    };
    await verifyRecoveryAttestation(attested, verifyQuote);
    expect(asked).toEqual([{ quoteB64: 'cXVvdGU=', nonce: binding.nonce, reportDataSuffix: binding.binding }]);
    const otherKey = { ...attested, attestation: { ...attested.attestation, receiptKey: '00'.repeat(32) } };
    await expect(verifyRecoveryAttestation(otherKey, verifyQuote)).rejects.toThrow(/signed/);
    await expect(verifyRecoveryAttestation({ ...header, attestation: null }, verifyQuote)).rejects.toThrow(
      /no attestation/,
    );
    const { governance: _governance, ...noGovernance } = attested.attestation;
    await expect(verifyRecoveryAttestation({ ...attested, attestation: noGovernance }, verifyQuote)).rejects.toThrow(
      'names no governance',
    );
  });

  // Core's `verify_attestation` takes only `receipt-key.v4`: the Ed25519-only attestation a node
  // wrote beside a format-2 file before the hybrid release is refused, whatever its quote binds.
  it('refuses the Ed25519-only receipt-key.v3 attestation of a format-2 file', async () => {
    const header = await verifyRecoveryHeader(fixtureV2);
    const asked: unknown[] = [];
    const verifyQuote = async (args: unknown) => {
      asked.push(args);
      return true;
    };
    const attestation = {
      quote: 'cXVvdGU=',
      nonce: binding.nonce,
      cluster: binding.cluster,
      node: binding.node,
      receiptKey: binding.signingKey,
      governance: binding.governance as Governance,
    };
    const attested = { ...header, cluster: binding.cluster, node: binding.node, signingKey: binding.signingKey, attestation };
    await expect(verifyRecoveryAttestation(attested, verifyQuote)).rejects.toThrow('names no hybrid receipt key');
    // A hybrid key whose Ed25519 half is not the one that signed is refused too.
    const other = { ...attestation, receiptKeyHybrid: '00'.repeat(32) + binding.signingKeyHybrid.slice(64) };
    await expect(verifyRecoveryAttestation({ ...attested, attestation: other }, verifyQuote)).rejects.toThrow(
      'not that of the receipt key',
    );
    expect(asked).toEqual([]);
  });
});
