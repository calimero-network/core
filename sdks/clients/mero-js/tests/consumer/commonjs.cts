// A CommonJS consumer resolves `./mpk` through `require`, which needs its `.d.cts`.
import { verifyPackage } from '@calimero-network/mero-js/mpk';

export const verdict: Promise<{ ok: true } | { ok: false; reason: string }> = verifyPackage(new Uint8Array(), '1.0.0-rc.44');
