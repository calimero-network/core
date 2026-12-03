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
  receiptKeyBinding,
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

// Made by core's `calimero_client::recovery` (seal_key, a header signed as a
// node signs one): what this module reads must be exactly what a node writes.
describe('recovery files sealed by a node', () => {
  it('checks the header and opens the data key with the holder secret', async () => {
    const header = await verifyRecoveryHeader(fixture);
    expect(header.kind).toBe('app');
    expect(header.holder).toEqual({ kind: 'org', id: 'org-1' });
    const key = await openDataKey(header, fromHexStr(fixture.secret));
    expect(hex(key)).toBe(fixture.dataKey);
  });

  it('refuses a header that is not the one signed', async () => {
    const changed = fixture.header.replace('"index":42', '"index":43');
    await expect(verifyRecoveryHeader({ ...fixture, header: changed })).rejects.toThrow(/signature/);
  });

  it('refuses another key', async () => {
    const header = await verifyRecoveryHeader(fixture);
    const { secret } = await newBackupKeyPair('x25519');
    await expect(openDataKey(header, secret)).rejects.toThrow(/not the one/);
  });

  it('derives the public key core derives', async () => {
    expect(await backupPublicKey(fromHexStr(fixture.secret), 'x25519')).toBe(fixture.public);
  });

  it('builds the holder recovery body only from that holder files', async () => {
    const listed = [{ name: 'app-app-1.0.0.rbak', header: fixture.header, signature: fixture.signature }];
    await expect(
      holderRecoveryBody({ kind: 'org', id: 'org-1' }, listed, fromHexStr(fixture.secret)),
    ).rejects.toThrow(/no holder file/);
    await expect(
      holderRecoveryBody({ kind: 'org', id: 'other' }, listed, fromHexStr(fixture.secret)),
    ).rejects.toThrow(/not org:other/);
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

  it('derives the X-Wing public key core derives, and makes X-Wing pairs by default', async () => {
    expect(await backupPublicKey(fromHexStr(fixtureV2.secret), 'x-wing')).toBe(fixtureV2.public);
    const pair = await newBackupKeyPair();
    expect(pair.publicKey.length).toBe(2432);
    expect(await backupPublicKey(pair.secret, 'x-wing')).toBe(pair.publicKey);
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
      /hybrid key/,
    );
  });
});

// Core's `attestation_nonce` and `receipt_key_binding` (v3) of the fixture's
// signing key under the default governance, for its cluster and node.
describe('a recovery file attestation', () => {
  it('binds the nonce and the receipt key as core does', async () => {
    expect(await recoveryAttestationNonce(binding.cluster, binding.node)).toBe(binding.nonce);
    const key = fromHexStr(binding.signingKey);
    expect(await receiptKeyBinding(key, binding.governance as Governance, binding.cluster, binding.node)).toBe(binding.binding);
    // Another node's quote binds other bytes.
    expect(await receiptKeyBinding(key, binding.governance as Governance, binding.cluster, binding.node + 1)).not.toBe(
      binding.binding,
    );
  });

  it('asks the quote verifier for that nonce and binding, and refuses another key', async () => {
    const header = await verifyRecoveryHeader(fixture);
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
});
