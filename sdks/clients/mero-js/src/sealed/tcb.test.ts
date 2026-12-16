import { describe, expect, it } from 'vitest';

import { requireTcbList } from './tcb.js';

describe('requireTcbList', () => {
  const ok = (statuses: unknown[]) => () => requireTcbList(statuses as string[], 'release');

  it('accepts uptodate, with or without outofdate, in any case', () => {
    expect(ok(['uptodate'])).not.toThrow();
    expect(ok(['UpToDate', 'uptodate'])).not.toThrow();
    expect(ok(['uptodate', 'outofdate'])).not.toThrow();
    expect(ok(['OutOfDate', ' UpToDate '])).not.toThrow();
  });

  it('refuses another status, or a list without uptodate', () => {
    expect(ok(['uptodate', 'outofdate', 'revoked'])).toThrow('only ["uptodate"]');
    expect(ok(['uptodate', 'SWHardeningNeeded'])).toThrow('only ["uptodate"]');
    expect(ok(['outofdate'])).toThrow('only ["uptodate"]');
    expect(ok([])).toThrow('only ["uptodate"]');
  });

  it('refuses a list that holds anything but strings', () => {
    expect(ok(['uptodate', 7])).toThrow('only ["uptodate"]');
    expect(ok(['uptodate', ['outofdate']])).toThrow('only ["uptodate"]');
  });
});
