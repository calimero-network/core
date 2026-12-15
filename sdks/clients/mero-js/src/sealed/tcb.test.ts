import { describe, expect, it } from 'vitest';

import { requireTcbRecoveryAck } from './tcb.js';

describe('requireTcbRecoveryAck', () => {
  const ok = (statuses: string[], ack?: unknown) => () => requireTcbRecoveryAck(statuses, ack, 'release');

  it('accepts uptodate alone, with or without an acknowledgement', () => {
    expect(ok(['uptodate'])).not.toThrow();
    expect(ok(['UpToDate', 'uptodate'], 'recovery')).not.toThrow();
  });

  it('accepts uptodate plus outofdate only with a non-blank acknowledgement string', () => {
    expect(ok(['uptodate', 'outofdate'], 'tcb recovery 2026-12')).not.toThrow();
    expect(ok(['uptodate', 'outofdate'])).toThrow('tcb_recovery_ack');
    expect(ok(['uptodate', 'outofdate'], '   ')).toThrow('tcb_recovery_ack');
    expect(ok(['uptodate', 'outofdate'], true)).toThrow('tcb_recovery_ack');
  });

  it('refuses a list that holds anything but strings', () => {
    expect(ok(['uptodate', 7 as unknown as string], 'recovery')).toThrow('tcb_recovery_ack');
    expect(ok(['uptodate', ['outofdate'] as unknown as string], 'recovery')).toThrow('tcb_recovery_ack');
  });

  it('never accepts another status, or a list without uptodate, even acknowledged', () => {
    expect(ok(['uptodate', 'outofdate', 'revoked'], 'recovery')).toThrow('tcb_recovery_ack');
    expect(ok(['uptodate', 'SWHardeningNeeded'], 'recovery')).toThrow('tcb_recovery_ack');
    expect(ok(['outofdate'], 'recovery')).toThrow('tcb_recovery_ack');
    expect(ok([], 'recovery')).toThrow('tcb_recovery_ack');
  });
});
