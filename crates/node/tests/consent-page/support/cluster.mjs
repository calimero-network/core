import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { createServer } from 'node:net';
import path from 'node:path';
import { MEROD } from './env.mjs';

export const OPS_TOKEN = 'consentops000000000000000000000000';
const OPERATOR_SEED = '09'.repeat(32); // the node tests' operator key
const OPERATOR_PUBLIC = 'fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618'; // its verify key

/** The operator's key file in a run's directory. */
export const operatorKey = (dir) => path.join(dir, 'operator.key');

function freePort() {
  return new Promise((ok, fail) => {
    const s = createServer();
    s.on('error', fail);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => ok(port));
    });
  });
}

/** Three `merod run --dev` processes. Their public URL is `localhost`, the passkey's RP id. */
export async function startCluster(dir) {
  fs.writeFileSync(operatorKey(dir), OPERATOR_SEED);
  const ports = [await freePort(), await freePort(), await freePort()];
  const urls = ports.map((p) => `http://localhost:${p}`);
  const peers = urls.map((u, i) => `${i + 1}=${u}/`).join(',');
  const procs = urls.map((url, i) => {
    const log = fs.openSync(path.join(dir, `node${i + 1}.log`), 'w');
    return spawn(
      MEROD,
      [
        'run',
        ...['--node-id', String(i + 1), '--listen', `127.0.0.1:${ports[i]}`, '--public-url', `${url}/`],
        ...['--data-dir', path.join(dir, `node${i + 1}`), '--peers', peers, '--cluster', 'consent-page'],
        ...['--dev', '--rp-id', 'localhost', '--apps-domain', 'localhost'],
        ...['--origins', 'http://localhost:3000', '--ops-token', OPS_TOKEN],
        ...['--operator-key', OPERATOR_PUBLIC],
        ...(i === 0 ? ['--bootstrap'] : []),
      ],
      { stdio: ['ignore', log, log] },
    );
  });
  const deadline = Date.now() + 60_000;
  for (;;) {
    try {
      const h = await (await fetch(`${urls[0]}/health`)).json();
      if (h.systemLeader) break;
    } catch {
      // not up yet
    }
    if (Date.now() > deadline) throw new Error('the cluster did not come up');
    await new Promise((r) => setTimeout(r, 300));
  }
  // The leader registers the nodes and mints the first session key.
  await new Promise((r) => setTimeout(r, 2500));
  return {
    ports,
    stop() {
      for (const p of procs) p.kill('SIGTERM');
    },
  };
}
