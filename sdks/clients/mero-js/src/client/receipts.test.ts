import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it, vi } from 'vitest';

import { fromHex, hex } from '../crypto/internal.js';
import { MOCK_QUOTE_HEADER, type NodePolicy } from '../runtime/attestation.js';
import type { Governance } from './approvals.js';
import { jcs } from '../package/pack.js';
import { privateKey } from './recovery-key.js';
import { governanceCanonical, receiptKeyBinding } from '../recovery/backup-files.js';
import binding from '../recovery/rust-binding.json';
import { CalimeroClient } from './calimero-client.js';
import {
  jobAssignmentMessage,
  jobKeyBinding,
  jobRunAttestation,
  jobScratchBinding,
  reportMessage,
  verifyAppCluster,
  verifyJobAttestation,
  verifyJobReceipt,
  verifyJobReceiptSignature,
  type JobAssignment,
  type JobExpect,
  type JobReceipt,
  verifyJobRuns,
  verifyReceiptKey,
  type ReceiptAnswer,
  type ReceiptKeyDoc,
  type ReportFields,
} from './receipts.js';

// core's `receipt_vectors` test output, read where core keeps it (crates/client/tests/fixtures).
interface Vectors {
  bindings: { receiptKey: string; governance: Governance; governanceCanonical: string; cluster: string; node: number; binding: string }[];
  nonce: string;
  cluster: string;
  governance: Governance;
  nodes: Record<string, string>;
  mockDoc: ReceiptKeyDoc;
  unboundMockDoc: ReceiptKeyDoc;
  loneSurrogateAnswerText: string;
  loneSurrogateNodeAnswerText: string;
  reportMessages: (ReportFields & { messageHex: string; sha256: string })[];
  assignmentMessages: { app: string; run: string; attempt: number; assignment: JobAssignment; messageHex: string; sha256: string }[];
  jobKeyBindings: { transportKey: string; jobKey: string; release: string; cluster: string; node: number; clusterIdentity: string | null; slots: number; binding: string }[];
  jobScratchBindings: { inner: string; scratch: string; kms: Record<string, unknown> | null; binding: string }[];
  jobRunReceipt: { clusterIdentity: string; jobNonce: string; answer: ReceiptAnswer; handedOnAnswer: ReceiptAnswer; largeFileAnswer: ReceiptAnswer; expect: JobExpect; refused: { what: string; stage: 'signature' | 'runs'; error?: string; expect?: JobExpect; ops: [string, unknown?][] }[] };
}
const v = JSON.parse(
  readFileSync(fileURLToPath(new URL('../../../../../crates/client/tests/fixtures/receipt-vectors.json', import.meta.url)), 'utf8'),
) as Vectors;

/** `base` with the `[pointer, value]` sets and `[pointer]` removals of `ops` applied (the file keeps each refused answer as its edits). */
function patched<T>(base: T, ops: [string, unknown?][]): T {
  const out = structuredClone(base) as Record<string, unknown>;
  for (const [path, ...value] of ops) {
    const keys = path.split('/').slice(1);
    const last = keys.pop() as string;
    const holder = keys.reduce<any>((o, k) => o[k], out);
    if (value.length === 0) delete holder[last];
    else holder[last] = value[0];
  }
  return out as T;
}

const MOCK: NodePolicy = { allowMock: true };
const APP = 'app-1';
const nonce = fromHex(v.nonce, 'nonce', 32);
const keyOf = (node: string) => fromHex(v.nodes[node], 'key', 32);

const mockQuote = (n: Uint8Array, suffix: string) => {
  const q = new Uint8Array([...new TextEncoder().encode(MOCK_QUOTE_HEADER), ...n, ...fromHex(suffix, 'suffix', 32)]);
  return btoa(String.fromCharCode(...q));
};

interface Replica {
  node: number;
  /** The node id the document claims; defaults to `node`. */
  docNode?: number;
  /** What the quote binds, defaulting to the right cluster, node and governance. */
  bind?: { cluster?: string; node?: number; governance?: Governance };
  governance?: Governance;
  error?: string;
  /** Use the unbound `receipt-key.v2` form. */
  unbound?: boolean;
}

/** A client whose `apps.attestation` answers with the replicas, quoting over the nonce it was asked with. */
function cluster(replicas: Replica[], entryCluster = v.cluster) {
  return {
    apps: {
      attestation: async ({ nonce: asked }: { app: string; nonce: string }) => ({
        appId: APP,
        cluster: entryCluster,
        replicas: await Promise.all(
          replicas.map(async (r) => {
            if (r.error) return { node: r.node, error: r.error };
            const key = keyOf(String(r.node));
            const governance = r.governance ?? v.governance;
            const bound = r.bind ?? {};
            const suffix = r.unbound
              ? await unboundBinding(key, governance)
              : await receiptKeyBinding(key, bound.governance ?? governance, bound.cluster ?? entryCluster, bound.node ?? r.node);
            return {
              node: r.node,
              attestation: {
                quote: mockQuote(fromHex(asked, 'nonce', 32), suffix),
                transportKey: hex(new Uint8Array(32)),
                appHash: hex(new Uint8Array(32)),
                nonce: asked,
                release: { version: '2.3.109', profile: 'locked-read-only' },
                cluster: bound.cluster ?? entryCluster,
                node: r.docNode ?? r.node,
                mock: true,
                receiptKey: hex(key),
                governance,
              },
            };
          }),
        ),
      }),
    },
  } as unknown as Parameters<typeof verifyAppCluster>[0];
}

async function unboundBinding(key: Uint8Array, governance: Governance): Promise<string> {
  const g = new Uint8Array(await crypto.subtle.digest('SHA-256', governanceCanonical(governance)));
  const all = new Uint8Array([...new TextEncoder().encode('calimero.tee-attest.receipt-key.v2'), ...key, ...g]);
  return hex(new Uint8Array(await crypto.subtle.digest('SHA-256', all)));
}

describe('receiptKeyBinding (core receipt_key_binding)', () => {
  it('matches every vector core produced', async () => {
    for (const b of v.bindings) {
      expect(new TextDecoder().decode(governanceCanonical(b.governance))).toBe(b.governanceCanonical);
      expect(await receiptKeyBinding(fromHex(b.receiptKey, 'key', 32), b.governance, b.cluster, b.node)).toBe(b.binding);
    }
  });

  it('drops defaults and keeps field order whatever the node serialized', () => {
    const noisy = { signUp: 'open', outbound: 'owner', deployers: 'operator', releases: 'owner', deployments: 'open', appUpgrades: 'owner' };
    expect(new TextDecoder().decode(governanceCanonical(noisy as Governance))).toBe(
      '{"releases":"owner","appUpgrades":"owner","outbound":"owner"}',
    );
    expect(() => governanceCanonical({ ...noisy, releases: 'nobody' } as unknown as Governance)).toThrow('releases');
  });
});

describe('verifyReceiptKey over core mock documents', () => {
  it('accepts the document core accepts, and answers its key and governance', async () => {
    const got = await verifyReceiptKey(v.mockDoc, nonce, v.cluster, 1, MOCK);
    expect(hex(got.key)).toBe(v.nodes['1']);
    expect(got.governance).toEqual(v.governance);
  });

  it('refuses the unbound receipt-key.v2 quote', async () => {
    await expect(verifyReceiptKey(v.unboundMockDoc, nonce, v.cluster, 1, MOCK)).rejects.toThrow('does not bind');
  });

  it("refuses another node's or cluster's binding", async () => {
    await expect(verifyReceiptKey(v.mockDoc, nonce, v.cluster, 2, MOCK)).rejects.toThrow('does not bind');
    await expect(verifyReceiptKey(v.mockDoc, nonce, 'other', 1, MOCK)).rejects.toThrow('does not bind');
  });

  it('refuses a mock quote without allowMock', async () => {
    await expect(verifyReceiptKey(v.mockDoc, nonce, v.cluster, 1, {})).rejects.toThrow('mock quote refused');
  });

  it('refuses a document without a receipt key or governance', async () => {
    await expect(verifyReceiptKey({ ...v.mockDoc, receiptKey: undefined }, nonce, v.cluster, 1, MOCK)).rejects.toThrow('no receipt key');
    await expect(verifyReceiptKey({ ...v.mockDoc, governance: undefined }, nonce, v.cluster, 1, MOCK)).rejects.toThrow('no governance');
  });
});

describe('verifyAppCluster', () => {
  it('answers each replica key and the shared governance', async () => {
    const got = await verifyAppCluster(cluster([{ node: 1 }, { node: 2 }]), APP, MOCK);
    expect([...got.keys].map(([n, k]) => [n, hex(k)])).toEqual([
      [1, v.nodes['1']],
      [2, v.nodes['2']],
    ]);
    expect(got.governance).toEqual(v.governance);
  });

  it('refuses a quote bound to another node id than the one named', async () => {
    await expect(verifyAppCluster(cluster([{ node: 1, bind: { node: 2 } }]), APP, MOCK)).rejects.toThrow('replica 1');
  });

  it('refuses a quote bound to another cluster than the entry node names', async () => {
    await expect(verifyAppCluster(cluster([{ node: 1, bind: { cluster: 'other' } }]), APP, MOCK)).rejects.toThrow('replica 1');
  });

  it('refuses a document that answers as another node', async () => {
    await expect(verifyAppCluster(cluster([{ node: 1, docNode: 2 }]), APP, MOCK)).rejects.toThrow('answered as node 2');
  });

  it('refuses replicas that attest other governance', async () => {
    const other = { ...v.governance, releases: 'owner' } as Governance;
    await expect(verifyAppCluster(cluster([{ node: 1 }, { node: 2, governance: other }]), APP, MOCK)).rejects.toThrow(
      'replica 2 attests other governance',
    );
  });

  it('fails on any replica error', async () => {
    await expect(verifyAppCluster(cluster([{ node: 1 }, { node: 2, error: 'unreachable' }]), APP, MOCK)).rejects.toThrow(
      'replica 2 gave no attestation: unreachable',
    );
  });

  it('refuses the unbound quote of a pre-binding node', async () => {
    await expect(verifyAppCluster(cluster([{ node: 1, unbound: true }]), APP, MOCK)).rejects.toThrow('replica 1');
  });

  it('refuses mock quotes without allowMock, and an app with no replica', async () => {
    await expect(verifyAppCluster(cluster([{ node: 1 }]), APP, {})).rejects.toThrow('mock quote refused');
    await expect(verifyAppCluster(cluster([]), APP, MOCK)).rejects.toThrow('no replica of app-1 attested');
  });
});

describe('governanceCanonical against the code it replaced', () => {
  // The old binding hashed `JSON.stringify(governance)` of the node's own JSON.
  const shapes: Governance[] = [binding.governance as Governance, v.governance, ...v.bindings.map((b) => b.governance)];

  it('is byte-identical for every governance the Rust fixtures hold', () => {
    for (const g of shapes) {
      expect(governanceCanonical(g)).toEqual(new TextEncoder().encode(JSON.stringify(g)));
    }
  });
});

describe('the client verifies under its own policy', () => {
  it('fails, never passes, when the client was built with no attestation policy', async () => {
    const client = new CalimeroClient({ baseUrl: 'http://node.test', policy: undefined as unknown as NodePolicy });
    await expect(client.verifyAppCluster(APP)).rejects.toThrow('no attestation policy');
  });

  it('uses the policy the client was built with: a mock quote needs allowMock there', async () => {
    const refused = new CalimeroClient({ baseUrl: 'http://node.test', policy: {} });
    // Routes answer through the sealed channel; stand in the attestation route directly.
    Object.assign(refused, { apps: cluster([{ node: 1 }]).apps });
    await expect(refused.verifyAppCluster(APP)).rejects.toThrow('mock quote refused');
    const allowed = new CalimeroClient({ baseUrl: 'http://node.test', policy: MOCK });
    Object.assign(allowed, { apps: cluster([{ node: 1 }]).apps });
    expect([...(await allowed.verifyAppCluster(APP)).keys.keys()]).toEqual([1]);
  });
});

type Doc = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any
const held = v.jobRunReceipt.expect;

/** An answer for the job receipt `receipt`, signed by node 1's key (the Rust program's seed), as the node would. */
async function signed(receipt: unknown, node: unknown = 1): Promise<ReceiptAnswer> {
  const key = await privateKey(new Uint8Array(32).fill(11), false);
  const message = new TextEncoder().encode(`calimero.job.receipt.v1\0${jcs(receipt as Parameters<typeof jcs>[0], true)}`);
  const sig = new Uint8Array(await crypto.subtle.sign('Ed25519', key, message));
  return { receipt, node, signature: hex(sig) };
}
const goodReceipt = () => structuredClone(v.jobRunReceipt.answer.receipt) as Doc;
const goodAnswer = v.jobRunReceipt.answer;

/** Rejects with a plain `Error` carrying `message`, never a `TypeError` from poking at bad input. */
async function refuses(p: Promise<unknown>, message: string | RegExp) {
  const error = await p.then(
    () => undefined,
    (e: unknown) => e,
  );
  expect(error).toBeInstanceOf(Error);
  expect(error).not.toBeInstanceOf(TypeError);
  expect((error as Error).message).toMatch(message);
}
const check = async (answer: unknown) => (await verifyJobReceipt(answer as ReceiptAnswer, keyOf('1'), held)).receipt;

describe('the receipt is for this cluster', () => {
  it('answers the cluster every quote bound', async () => {
    expect((await verifyAppCluster(cluster([{ node: 1 }]), APP, MOCK)).cluster).toBe(v.cluster);
  });
});

describe('the receipt keeps to core schema', () => {
  it('accepts a signed receipt with an absent or null optional field', async () => {
    const r = goodReceipt();
    r.reason = null;
    expect((await check(await signed(r))).job).toBe(held.job);
  });

  const mutations: [string, (r: Doc) => void, RegExp][] = [
    ['an unknown field', (r) => (r.extra = 1), /receipt\.extra is not a known field/],
    ['a missing field', (r) => delete r.runner, /receipt\.runner is missing/],
    ['a wrong type', (r) => (r.state = 5), /receipt\.state is not a string/],
    ['a negative size', (r) => (r.inputs[0].size = -1), /inputs\[0\]\.size is not an unsigned integer/],
    ['an unknown nested field', (r) => (r.usage.extra = 1), /usage\.extra is not a known field/],
    ['a wrong nested type', (r) => (r.runs[0].index = '0'), /runs\[0\]/],
  ];
  for (const [name, mutate, message] of mutations) {
    it(`refuses ${name}, even under a valid signature`, async () => {
      const r = goodReceipt();
      mutate(r);
      await refuses(check(await signed(r)), message);
    });
  }
});

describe('node ids', () => {
  it('refuses a replica or document whose node is not a node id', async () => {
    const odd = (patch: (a: any) => void) => { // eslint-disable-line @typescript-eslint/no-explicit-any
      const c = cluster([{ node: 1 }]);
      const ask = c.apps.attestation.bind(c.apps);
      c.apps.attestation = async (args) => {
        const a = (await ask(args)) as any; // eslint-disable-line @typescript-eslint/no-explicit-any
        patch(a);
        return a;
      };
      return verifyAppCluster(c, APP, MOCK);
    };
    await refuses(odd((a) => (a.replicas[0].node = '1')), 'not a node id');
    await refuses(odd((a) => (a.replicas[0].attestation.node = '1')), 'not a node id');
    await refuses(odd((a) => (a.replicas[0].node = 2 ** 53)), 'not a node id');
  });
});

describe('hex is read as core reads it', () => {
  it('accepts an upper-case signature', async () => {
    const answer = { ...goodAnswer, signature: (goodAnswer.signature as string).toUpperCase() };
    expect((await check(answer)).job).toBe(held.job);
  });

  it('refuses a padded signature, which fromHex would trim', async () => {
    await refuses(check({ ...goodAnswer, signature: ` ${goodAnswer.signature as string}\n` }), 'signature');
  });

  it('refuses a padded receipt key', async () => {
    const c = cluster([{ node: 1 }]);
    const ask = c.apps.attestation.bind(c.apps);
    c.apps.attestation = async (args) => {
      const a = (await ask(args)) as any; // eslint-disable-line @typescript-eslint/no-explicit-any
      a.replicas[0].attestation.receiptKey = ` ${a.replicas[0].attestation.receiptKey}`;
      return a;
    };
    await refuses(verifyAppCluster(c, APP, MOCK), 'receipt key');
  });
});

describe('what is returned is what was signed', () => {
  it('returns the receipt parsed from the verified bytes, whatever getters the input had', async () => {
    const r = goodReceipt();
    let reads = 0;
    const real = r.state;
    Object.defineProperty(r, 'state', { enumerable: true, get: () => (reads++ === 0 ? real : 'other') });
    const receipt = await check({ ...(await signed(goodReceipt())), receipt: r });
    expect(receipt.state).toBe(real);
  });

  it('returns the governance from its canonical fields only', async () => {
    const c = cluster([{ node: 1 }]);
    const ask = c.apps.attestation.bind(c.apps);
    c.apps.attestation = async (args) => {
      const a = (await ask(args)) as any; // eslint-disable-line @typescript-eslint/no-explicit-any
      a.replicas[0].attestation.governance = { ...a.replicas[0].attestation.governance, evil: 1 };
      return a;
    };
    expect((await verifyAppCluster(c, APP, MOCK)).governance).toEqual(v.governance);
  });
});

describe('malformed input is an Error', () => {
  for (const [name, answer] of [
    ['a null answer', null],
    ['a non-string signature', { ...goodAnswer, signature: 5 }],
    ['an undefined receipt', { ...goodAnswer, receipt: undefined }],
    ['a receipt that is a string', { ...goodAnswer, receipt: 'x' }],
  ] as [string, unknown][]) {
    it(`rejects ${name}`, async () => {
      await refuses(check(answer), /./);
    });
  }

  it('rejects replicas that are not an array, and a replica with neither an attestation nor an error', async () => {
    const answer = (replicas: unknown) => ({ apps: { attestation: async () => ({ appId: APP, cluster: v.cluster, replicas }) } }) as never;
    await refuses(verifyAppCluster(answer('x'), APP, MOCK), 'malformed attestation');
    await refuses(verifyAppCluster(answer([{ node: 1 }]), APP, MOCK), 'neither an attestation nor an error');
    await refuses(verifyAppCluster(answer([null]), APP, MOCK), 'not an object');
  });

});

describe("each job's report (core receipt_vectors)", () => {
  it('rebuilds every report message core signs, and its hash', async () => {
    for (const m of v.reportMessages) {
      const message = reportMessage(m);
      expect(hex(message)).toBe(m.messageHex);
      expect(hex(new Uint8Array(await crypto.subtle.digest('SHA-256', message)))).toBe(m.sha256);
    }
  });

  it('rebuilds every assignment digest message core hashes', async () => {
    expect(v.assignmentMessages.length).toBeGreaterThan(0);
    for (const m of v.assignmentMessages) {
      const message = jobAssignmentMessage(m.app, m.run, m.attempt, m.assignment);
      expect(hex(message)).toBe(m.messageHex);
      expect(hex(new Uint8Array(await crypto.subtle.digest('SHA-256', message)))).toBe(m.sha256);
    }
  });

  it('refuses an assignment it cannot write', () => {
    const { app, run, attempt, assignment: a } = v.assignmentMessages[0];
    expect(() => jobAssignmentMessage(app, run, attempt, { ...a, caller: 'AB' })).toThrow('lowercase hex');
    expect(() => jobAssignmentMessage(app, run, attempt, { ...a, caller: 'abc' })).toThrow('lowercase hex');
    expect(() => jobAssignmentMessage(app, run, attempt, { ...a, startTsMs: '18446744073709551616' })).toThrow('not a decimal integer');
    expect(() => jobAssignmentMessage(app, run, attempt, { ...a, bundle: 'AB'.repeat(32) })).toThrow('lowercase hex digits');
  });

  it('rebuilds every job key binding core computes', async () => {
    for (const b of v.jobKeyBindings) {
      const identity = b.clusterIdentity === null ? undefined : fromHex(b.clusterIdentity, 'identity', 32);
      const got = await jobKeyBinding(fromHex(b.transportKey, 'key', 32), fromHex(b.jobKey, 'key', 32), b.release, b.cluster, b.node, identity, b.slots);
      expect(got).toBe(b.binding);
    }
  });

  it('rebuilds every job scratch binding core computes', async () => {
    expect(v.jobScratchBindings.length).toBeGreaterThan(0);
    for (const b of v.jobScratchBindings) {
      expect(await jobScratchBinding(b.inner, b.scratch, (b.kms ?? undefined) as Parameters<typeof jobScratchBinding>[2])).toBe(b.binding);
    }
  });

  it('refuses a number or a hash it cannot write', () => {
    const [good] = v.reportMessages;
    expect(() => reportMessage({ ...good, usage: ['18446744073709551616', '0', '0'] })).toThrow('not a decimal integer');
    expect(() => reportMessage({ ...good, usage: ['+1', '0', '0'] })).toThrow('not a decimal integer');
    expect(() => reportMessage({ ...good, usage: ['1', '0', ''] })).toThrow('not a decimal integer');
    expect(() => reportMessage({ ...good, assignment: good.assignment.toUpperCase() })).toThrow('lowercase hex');
    expect(() => reportMessage({ ...good, outputs: [{ ...good.outputs[0], size: 2 ** 64 }] })).toThrow('past 2^64-1');
  });
});

const JOB_KEY = hex(fromHex(v.jobKeyBindings[0].jobKey, 'job key', 32));
const loadRun = (r: Doc): Doc => r.runs[1];
const mergeRun = (r: Doc): Doc => r.runs[2];
// No later run reads its outputs, so a test can rewrite them.
const lastRun = (r: Doc): Doc => r.runs[3];

/** Refuses the job receipt `r` at its runs. */
const refusedAs = (r: Doc, message: string | RegExp) => refuses(verifyJobRuns(r as JobReceipt), message);

/** Refuses the attestation `r` carries for the job key, as the client's policy checks it. */
const attestedAs = (r: Doc, message: string | RegExp, policy: NodePolicy = MOCK) =>
  refuses(verifyJobAttestation(r as JobReceipt, v.cluster, JOB_KEY, 4, policy), message);
const attested = (r: Doc, policy: NodePolicy = MOCK) => verifyJobAttestation(r as JobReceipt, v.cluster, JOB_KEY, 4, policy);

/** Re-signs the report of `run` with the job key (seed 0x41) over the fields it now has, as the job node would. */
async function rereport(r: Doc, run: Doc, reason: string | null, seed = 0x41) {
  const message = reportMessage({
    assignment: run.assignmentDigest,
    app: r.app,
    run: run.run,
    attempt: run.attempt,
    reason,
    message: run.job.message ?? '',
    resultSha256: run.job.resultSha256,
    outputs: run.outputs.map((o: Doc, i: number) => ({ ...o, segments: run.job.segments[i] })),
    usage: [run.usage.cpuMicros, run.usage.gibMicros, run.usage.fuel],
    log: run.job.log,
  });
  const key = await privateKey(new Uint8Array(32).fill(seed), false);
  run.reportSha256 = hex(new Uint8Array(await crypto.subtle.digest('SHA-256', message)));
  run.signature = hex(new Uint8Array(await crypto.subtle.sign('Ed25519', key, message)));
}

describe('a job-signed receipt', () => {
  it('verifies and names the one job key and its node', async () => {
    const keys = await verifyJobRuns(goodReceipt() as JobReceipt);
    expect([...keys]).toEqual([[JOB_KEY, 4]]);
  });

  it('verifies with a done report with no log, and a failure that carries its message', async () => {
    const r = goodReceipt();
    lastRun(r).job.log = null;
    await rereport(r, lastRun(r), null);
    await verifyJobRuns(r as JobReceipt);
    Object.assign(lastRun(r), { outcome: 'failed:app-error', outputs: [] });
    Object.assign(lastRun(r).job, { message: 'invalid input: row 7', segments: [] });
    await rereport(r, lastRun(r), 'app-error');
    await verifyJobRuns(r as JobReceipt);
  });

  it('verifies a cancel the job reported as failed:cancelled and as cancelled', async () => {
    for (const outcome of ['failed:cancelled', 'cancelled']) {
      const r = goodReceipt();
      Object.assign(lastRun(r), { outcome, outputs: [] });
      Object.assign(lastRun(r).job, { segments: [], log: null });
      await rereport(r, lastRun(r), 'cancelled');
      await verifyJobRuns(r as JobReceipt);
    }
  });

  it('refuses a report that says it was not cancelled when the job reported a cancel', async () => {
    const r = goodReceipt();
    Object.assign(lastRun(r), { outcome: 'cancelled', outputs: [] });
    Object.assign(lastRun(r).job, { segments: [], log: null });
    await rereport(r, lastRun(r), null);
    await refusedAs(r, 'the report hash is not that of what the proof says');
  });
});

describe('anything the job did not sign is refused', () => {
  const edits: [string, (r: Doc) => void][] = [
    ['signature', (r) => (loadRun(r).signature = '06'.repeat(64))],
    ['job key', (r) => (loadRun(r).jobKey = '08'.repeat(32))],
    ['assignment', (r) => (loadRun(r).assignmentDigest = '45'.repeat(32))],
    ['attempt', (r) => (loadRun(r).attempt = 3)],
    ['outcome', (r) => (loadRun(r).outcome = 'failed:trap')],
    ['output id', (r) => (loadRun(r).outputs[0].id = '11'.repeat(32))],
    ['output size', (r) => (loadRun(r).outputs[0].size += 1)],
    ['output hash', (r) => (loadRun(r).outputs[0].sha256 = '99'.repeat(32))],
    [
      'dropped output',
      (r) => {
        loadRun(r).outputs.pop();
        loadRun(r).job.segments.pop();
      },
    ],
    ['segment count', (r) => loadRun(r).job.segments.pop()],
    ['an extra segment list', (r) => loadRun(r).job.segments.push([])],
    ['segment', (r) => (loadRun(r).job.segments[0][0] = '77'.repeat(32))],
    ['result', (r) => (loadRun(r).job.resultSha256 = '34'.repeat(32))],
    ['message', (r) => (loadRun(r).job.message = 'bang')],
    ['usage', (r) => (loadRun(r).usage.fuel = String(BigInt(loadRun(r).usage.fuel) + 1n))],
    ['report hash', (r) => (loadRun(r).reportSha256 = '00'.repeat(32))],
  ];
  for (const [what, edit] of edits) {
    it(`the ${what}`, async () => {
      const r = goodReceipt();
      edit(r);
      await refusedAs(r, /j7-3-0:s0\.0|job evidence|segments/);
    });
  }

  it('the job evidence', async () => {
    const r = goodReceipt();
    delete loadRun(r).job;
    await refusedAs(r, 'has no job evidence');
  });

  it('a hash spelled in upper case', async () => {
    const r = goodReceipt();
    loadRun(r).assignmentDigest = loadRun(r).assignmentDigest.toUpperCase();
    await refusedAs(r, 'lowercase hex');
  });

  it('a job key or result hash spelled in upper case', async () => {
    const upperKey = goodReceipt();
    loadRun(upperKey).jobKey = loadRun(upperKey).jobKey.toUpperCase();
    await refusedAs(upperKey, 'lowercase hex');
    const upperResult = goodReceipt();
    loadRun(upperResult).job.resultSha256 = loadRun(upperResult).job.resultSha256.toUpperCase();
    await refusedAs(upperResult, 'lowercase hex');
  });

  // With a lax Ed25519 (some browsers) only verifyStrict's own checks refuse these, so they are tested alone.
  const SMALL_ORDER = [
    `01${'00'.repeat(31)}`, // identity
    `ec${'ff'.repeat(30)}7f`, // order 2
    '00'.repeat(32), // order 4
    `${'00'.repeat(31)}80`,
    'c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a', // order 8
    'c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa',
    '26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05',
    '26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85',
  ];
  const ORDER = 2n ** 252n + 27742317777372353535851937790883648493n;

  it('a small-order R or key, or a malleated S, even where Ed25519 itself would accept it', async () => {
    const lax = vi.spyOn(crypto.subtle, 'verify').mockResolvedValue(true);
    try {
      for (const point of SMALL_ORDER) {
        const smallR = goodReceipt();
        loadRun(smallR).signature = point + loadRun(smallR).signature.slice(64);
        await expect(verifyJobRuns(smallR as JobReceipt), `R ${point}`).rejects.toThrow('the job key did not sign');
        const smallKey = goodReceipt();
        loadRun(smallKey).jobKey = point;
        await expect(verifyJobRuns(smallKey as JobReceipt), `key ${point}`).rejects.toThrow('the job key did not sign');
      }
      const malleated = goodReceipt();
      const sig = loadRun(malleated).signature as string;
      const s = BigInt(`0x${sig.slice(64).match(/../g)!.reverse().join('')}`) + ORDER;
      loadRun(malleated).signature = sig.slice(0, 64) + s.toString(16).padStart(64, '0').match(/../g)!.reverse().join('');
      await expect(verifyJobRuns(malleated as JobReceipt)).rejects.toThrow('the job key did not sign');
      expect([...(await verifyJobRuns(goodReceipt() as JobReceipt))]).toEqual([[JOB_KEY, 4]]);
    } finally {
      lax.mockRestore();
    }
  });

  it('a signature by a small-order key, which verifies for any message in a lax check', async () => {
    const r = goodReceipt();
    const identity = `01${'00'.repeat(31)}`;
    loadRun(r).jobKey = identity;
    await rereport(r, loadRun(r), null);
    loadRun(r).signature = identity + '00'.repeat(32);
    await refusedAs(r, 'the job key did not sign');
  });
});

describe('a run the leader ended names no report, outputs or usage', () => {
  it('accepts the leader-ended run core lists, and every reason only the leader gives', async () => {
    for (const outcome of ['failed:lost', 'failed:refused', 'failed:timeout', 'failed:quota', 'failed:not-granted', 'failed:too-large', 'cancelled']) {
      const r = goodReceipt();
      mergeRun(r).outcome = outcome;
      await verifyJobRuns(r as JobReceipt);
    }
  });

  const edits: [string, (r: Doc) => void, string | RegExp][] = [
    ['outputs', (r) => mergeRun(r).outputs.push({ id: '10'.repeat(32), size: 1, sha256: '11'.repeat(32) }), 'by the leader'],
    ['usage', (r) => (mergeRun(r).usage.fuel = '5'), 'by the leader'],
    ['usage spelled 00', (r) => (mergeRun(r).usage.cpuMicros = '00'), 'by the leader'],
    ['a report hash', (r) => (mergeRun(r).reportSha256 = '05'.repeat(32)), 'by the leader'],
    ['a signature', (r) => (mergeRun(r).signature = '06'.repeat(64)), 'by the leader'],
    ['job evidence', (r) => (mergeRun(r).job = { ...loadRun(r).job, segments: [] }), 'by the leader'],
    ['done without a report', (r) => (mergeRun(r).outcome = 'done'), 'has no assignment digest'],
    ['a job failure without its report', (r) => (mergeRun(r).outcome = 'failed:fuel'), 'has no assignment digest'],
    ['a reason no run ends with', (r) => (mergeRun(r).outcome = 'failed:nonsense'), 'is not one a run ends with'],
    ['an unknown outcome', (r) => (mergeRun(r).outcome = 'exploded'), 'is not one a run ends with'],
  ];
  for (const [what, edit, message] of edits) {
    it(`refuses ${what}`, async () => {
      const r = goodReceipt();
      edit(r);
      await refusedAs(r, message);
    });
  }
});

describe('each job key carries its job node attestation', () => {
  const edits: [string, (r: Doc) => void, string | RegExp][] = [
    ['missing', (r) => delete r.jobAttestations, 'carries no attestation for it'],
    ['for another key', (r) => (r.jobAttestations[JOB_KEY].jobKey = '08'.repeat(32)), "attestation is another key's"],
    ['for no key', (r) => delete r.jobAttestations[JOB_KEY].jobKey, "attestation is another key's"],
    ['for another node', (r) => (r.jobAttestations[JOB_KEY].node = 5), 'not node 4 of eu-shared-1'],
    ['for another cluster', (r) => (r.jobAttestations[JOB_KEY].cluster = 'eu-other'), 'not node 4 of eu-shared-1'],
    ['for another cluster identity', (r) => (r.jobAttestations[JOB_KEY].clusterIdentity = '22'.repeat(32)), 'another cluster identity'],
    ['without a cluster identity', (r) => delete r.jobAttestations[JOB_KEY].clusterIdentity, 'another cluster identity'],
    ['without slots', (r) => delete r.jobAttestations[JOB_KEY].slots, 'slots are not a count'],
    ['with no slots', (r) => (r.jobAttestations[JOB_KEY].slots = 0), 'slots are not a count'],
    ['with more slots than a job node may take', (r) => (r.jobAttestations[JOB_KEY].slots = 65), 'slots are not a count'],
    ['under a receipt of another cluster identity', (r) => (r.cluster = '22'.repeat(32)), 'another cluster identity'],
    ['with a nonce that is not 32 bytes of hex', (r) => (r.jobAttestations[JOB_KEY].nonce = 'zz'), 'nonce is not 32 bytes of hex'],
  ];
  for (const [what, edit, message] of edits) {
    it(`refuses an attestation ${what}, naming the job key`, async () => {
      const r = goodReceipt();
      edit(r);
      await attestedAs(r, message);
    });
  }

  it('refuses a quote that binds another job key, node or cluster identity', async () => {
    const doc = (r: Doc) => r.jobAttestations[JOB_KEY];
    const rebind = async (r: Doc, over: { key?: string; node?: number; identity?: string; slots?: number }) => {
      const d = doc(r);
      const suffix = await jobKeyBinding(
        fromHex(d.transportKey, 'key', 32),
        fromHex(over.key ?? d.jobKey, 'key', 32),
        d.release.version,
        d.cluster,
        over.node ?? d.node,
        fromHex(over.identity ?? d.clusterIdentity, 'identity', 32),
        over.slots ?? d.slots,
      );
      d.quote = mockQuote(fromHex(d.nonce, 'nonce', 32), suffix);
    };
    for (const over of [{ key: '08'.repeat(32) }, { node: 5 }, { identity: '22'.repeat(32) }, { slots: 64 }]) {
      const r = goodReceipt();
      await rebind(r, over);
      await attestedAs(r, /does not bind/);
    }
    const ok = goodReceipt();
    await rebind(ok, {});
    await attested(ok);
  });

  it('takes a job node that names its scratch only when the quote binds it, with its KMS record', async () => {
    const quoted = async (r: Doc, scratch: string, kms: Record<string, unknown> | undefined, bindScratch: boolean) => {
      const d = r.jobAttestations[JOB_KEY];
      d.scratch = scratch;
      if (kms) d.kms = kms;
      const inner = await jobKeyBinding(
        fromHex(d.transportKey, 'key', 32),
        fromHex(d.jobKey, 'key', 32),
        d.release.version,
        d.cluster,
        d.node,
        fromHex(d.clusterIdentity, 'identity', 32),
        d.slots,
      );
      const suffix = bindScratch ? await jobScratchBinding(inner, scratch, kms as Parameters<typeof jobScratchBinding>[2]) : inner;
      d.quote = mockQuote(fromHex(d.nonce, 'nonce', 32), suffix);
      return r;
    };
    const kms = v.jobScratchBindings.find((b) => b.kms)?.kms ?? undefined;
    for (const [scratch, record] of [['memory', undefined], ['sealed', kms]] as const) {
      await attested(await quoted(goodReceipt(), scratch, record, true));
      await attestedAs(await quoted(goodReceipt(), scratch, record, false), /does not bind/);
    }
    // A quote bound to one scratch kind or KMS record is not another's.
    const other = await quoted(goodReceipt(), 'sealed', kms, true);
    other.jobAttestations[JOB_KEY].scratch = 'memory';
    await attestedAs(other, /does not bind/);
    const dropped = await quoted(goodReceipt(), 'sealed', kms, true);
    delete dropped.jobAttestations[JOB_KEY].kms;
    await attestedAs(dropped, /does not bind/);
  });

  it('refuses every mock quote under a policy without allowMock', async () => {
    await attestedAs(goodReceipt(), 'mock quote refused', {});
  });

  it('refuses a doc missing a required field, allows an unknown one, refuses attestations that are not a map', async () => {
    const r = goodReceipt();
    delete r.jobAttestations[JOB_KEY].transportKey;
    await refuses(check(await signed(r)), /jobAttestations\.[0-9a-f]+\.transportKey is missing/);
    const extra = goodReceipt();
    extra.jobAttestations[JOB_KEY].future = 1;
    expect((await check(await signed(extra))).job).toBe(held.job);
    const bad = goodReceipt();
    bad.jobAttestations = null;
    await refuses(check(await signed(bad)), /jobAttestations is not an object/);
  });
});

describe('the answer and the attestation keep to core schema', () => {
  it('refuses a field the answer does not have', async () => {
    await refuses(check({ ...goodAnswer, extra: 1 }), 'extra is not a known field');
  });

  it('refuses a u64 of 2^64, which core does not read', async () => {
    const r = goodReceipt();
    r.createdTsMs = 2 ** 64;
    await refuses(check(await signed(r)), 'unsigned integer in range');
  });

  it('refuses an attestation whose governance or kms is not an object', async () => {
    for (const field of ['governance', 'kms']) {
      const r = goodReceipt();
      r.jobAttestations[JOB_KEY][field] = 5;
      await refuses(check(await signed(r)), `${field} is not an object`);
    }
  });
});

describe('a job receipt (core receipt_vectors jobRunReceipt)', () => {
  const { answer, refused, jobNonce } = v.jobRunReceipt;

  it('verifies: its signature, its runs, and each job key attestation', async () => {
    const receipt = await verifyJobReceiptSignature(answer, keyOf('1'), held);
    const keys = await verifyJobRuns(receipt);
    expect(keys.size).toBeGreaterThan(0);
    for (const [key, node] of keys) {
      const doc = jobRunAttestation(receipt, receipt.jobAttestations![key].cluster, key, node);
      expect(doc.nonce).toBe(jobNonce);
      await verifyJobAttestation(receipt, doc.cluster, key, node, MOCK);
    }
  });

  it('is refused at the stage each refused vector names, and not before, for the reason it names', async () => {
    expect(refused.length).toBeGreaterThan(0);
    const reason = (e: unknown) => {
      expect(Object.getPrototypeOf(e)).toBe(Error.prototype); // the verifier's own refusal, not a TypeError
      return (e as Error).message;
    };
    for (const r of refused) {
      let said = '';
      const refusedAnswer = patched(answer, r.ops);
      const heldTo = r.expect ?? held;
      if (r.stage === 'signature') {
        said = await verifyJobReceiptSignature(refusedAnswer, keyOf('1'), heldTo).then(
          () => expect.fail(`${r.what} was not refused`),
          reason,
        );
      } else {
        const receipt = await verifyJobReceiptSignature(refusedAnswer, keyOf('1'), heldTo);
        said = await verifyJobRuns(receipt).then(() => expect.fail(`${r.what} was not refused`), reason);
      }
      if (r.error) expect(said, r.what).toContain(r.error);
    }
  });

  it('refuses a minVersion that is not a positive integer', async () => {
    for (const minVersion of [null, '2', 0, -1, 1.5, NaN]) {
      await expect(verifyJobReceiptSignature(answer, keyOf('1'), { ...held, minVersion } as unknown as JobExpect), String(minVersion)).rejects.toThrow('minVersion');
    }
  });

  it('refuses a run id spelled with a leading zero, a sign or another job', async () => {
    const receipt = await verifyJobReceiptSignature(answer, keyOf('1'), held);
    for (const run of ['t00', 't+1', 's0.01', 's0.', 'x0', '']) {
      const bad = { ...receipt, runs: [{ ...receipt.runs[0], run: `${receipt.job}:${run}` }] };
      await expect(verifyJobRuns(bad), run).rejects.toThrow('is no run of job');
    }
    await expect(verifyJobRuns({ ...receipt, runs: [{ ...receipt.runs[0], run: 'other:t0' }] })).rejects.toThrow('is no run of job');
  });

  it('refuses inherited runs without resumedFrom, of its own job, ticks, unreadable ids and out of order', async () => {
    const receipt = await verifyJobReceiptSignature(answer, keyOf('1'), held);
    const run = receipt.runs[0];
    const inherit = (r: string) => ({ ...receipt, resumedFrom: 'j1-1-1', inherited: [{ ...run, run: r }] });
    await expect(verifyJobRuns({ ...receipt, resumedFrom: undefined, inherited: [run] })).rejects.toThrow('resumed no job');
    await expect(verifyJobRuns(inherit(`${receipt.job}:s0.0`))).rejects.toThrow('no run of a job');
    await expect(verifyJobRuns(inherit('j1-1-1:t0'))).rejects.toThrow('is a tick');
    await expect(verifyJobRuns(inherit('nojob:s0.0'))).rejects.toThrow('is no job id');
    await expect(verifyJobRuns(inherit('j1-1-1:x'))).rejects.toThrow('is no run of job');
    const twice = inherit('j1-1-1:s0.0');
    twice.inherited.push(twice.inherited[0]);
    await expect(verifyJobRuns(twice)).rejects.toThrow();
  });

  it('refuses a run listed twice and a version 1 receipt', async () => {
    const receipt = await verifyJobReceiptSignature(answer, keyOf('1'), held);
    await expect(verifyJobRuns({ ...receipt, runs: [receipt.runs[0], receipt.runs[0]] })).rejects.toThrow('out of start order or twice');
    await expect(verifyJobRuns({ ...receipt, version: 1 })).rejects.toThrow('only version 2');
  });

  it('is held to the one-call verifier: strict by default, every refused vector refused', async () => {
    const ok = await verifyJobReceipt(answer, keyOf('1'), { app: held.app, job: held.job });
    expect(ok.keys.size).toBeGreaterThan(0);
    expect(ok.receipt.version).toBe(2);
    for (const r of refused.filter((r) => r.expect?.minVersion !== 1)) {
      const refusal = expect(verifyJobReceipt(patched(answer, r.ops), keyOf('1'), r.expect ?? held), r.what).rejects;
      await (r.error ? refusal.toThrow(r.error) : refusal.toThrow());
    }
  });

  it('refuses version 1 by default and at minVersion 1, and accepts it only with skipRuns, with no keys', async () => {
    const v1 = refused.find((r) => r.what === 'version 1')!;
    const v1Answer = patched(answer, v1.ops);
    await expect(verifyJobReceipt(v1Answer, keyOf('1'), { app: held.app, job: held.job })).rejects.toThrow('below the 2 expected');
    await expect(verifyJobReceipt(v1Answer, keyOf('1'), v1.expect!)).rejects.toThrow('only version 2');
    expect((await verifyJobReceiptSignature(v1Answer, keyOf('1'), v1.expect!)).version).toBe(1);
    const accepted = await verifyJobReceipt(v1Answer, keyOf('1'), { ...v1.expect!, skipRuns: true });
    expect(accepted.receipt.version).toBe(1);
    expect(accepted.keys.size).toBe(0);
  });

  it('verifies a receipt whose delivered file is 2^63 bytes, as the plain answer does', async () => {
    const receipt = await verifyJobReceiptSignature(v.jobRunReceipt.largeFileAnswer, keyOf('1'), held);
    expect(receipt.deliveries.some((d) => d.file.size >= 2 ** 63)).toBe(true);
    expect([...(await verifyJobRuns(receipt)).keys()]).toEqual([...(await verifyJobRuns(await verifyJobReceiptSignature(answer, keyOf('1'), held))).keys()]);
    expect((await verifyJobReceipt(v.jobRunReceipt.largeFileAnswer, keyOf('1'), held)).keys.size).toBeGreaterThan(0);
  });

  it('refuses a receipt whose runs fail, and accepts it with skipRuns', async () => {
    const bad = refused.find((r) => r.stage === 'runs')!;
    const badAnswer = patched(answer, bad.ops);
    await expect(verifyJobReceipt(badAnswer, keyOf('1'), held)).rejects.toThrow(bad.error ?? '');
    const skipped = await verifyJobReceipt(badAnswer, keyOf('1'), { ...held, skipRuns: true });
    expect(skipped.keys.size).toBe(0);
  });

  it('verifies an answer whose owner is the app\'s former owner, naming the same job key', async () => {
    const handed = v.jobRunReceipt.handedOnAnswer;
    const receipt = await verifyJobReceiptSignature(handed, keyOf('1'), held);
    expect((receipt as { owner?: string }).owner).toBe('former-owner-account');
    const keys = await verifyJobRuns(receipt);
    expect([...keys.keys()]).toEqual([...(await verifyJobRuns(await verifyJobReceiptSignature(answer, keyOf('1'), held))).keys()]);
    expect((await verifyJobReceipt(handed, keyOf('1'), held)).keys).toEqual(keys);
  });

  describe('a lone surrogate anywhere in the answer', () => {
    const inReceipt = () => JSON.parse(v.loneSurrogateAnswerText) as ReceiptAnswer;
    const inNode = () => JSON.parse(v.loneSurrogateNodeAnswerText) as ReceiptAnswer;
    const inKey = () => ({ ...answer, receipt: { ...(answer.receipt as object), ['k\ud800']: 1 } }) as ReceiptAnswer;
    const inUnknownField = () => ({ ...answer, node: 1, extra: ['\udc00'] }) as unknown as ReceiptAnswer;
    for (const [what, make] of Object.entries({ inReceipt, inNode, inKey, inUnknownField })) {
      it(`is refused before the signature or schema: ${what}`, async () => {
        await expect(verifyJobReceiptSignature(make(), keyOf('1'), held)).rejects.toThrow('lone surrogate');
        await expect(verifyJobReceipt(make(), keyOf('1'), held)).rejects.toThrow('lone surrogate');
      });
    }
  });
});
