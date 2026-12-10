import { describe, expect, it } from 'vitest';

import * as pkg from '../index.js';

// The receipt panel of a console builds on these, imported from the package entry point.
const HELPERS = [
  'jobKeyBinding',
  'jobRunAttestation',
  'jobScratchBinding',
  'reportMessage',
  'verifyAppCluster',
  'verifyJobAttestation',
  'verifyJobReceipt',
  'verifyJobReceiptSignature',
  'verifyJobRuns',
  'verifyReceiptKey',
] as const;

describe('the package entry point', () => {
  it.each(HELPERS)('exports %s', (name) => {
    expect(typeof pkg[name]).toBe('function');
  });
});
