import { describe, expect, it } from 'vitest';

import { errorFrom, LoginRequired, WrongNode } from './errors.js';
import { refusalFields } from './refusal.js';

// A cluster upgrades a node at a time, so a client hears both envelopes.
const common = (status: number, error: string, message: string, details?: unknown) => ({
  status,
  error,
  message,
  details,
});
const older = (_: number, code: string, message: string, details?: unknown) => ({
  error: { code, message, details },
});

describe('a refusal in either envelope', () => {
  it.each([
    ['the common', common],
    ['an older node\'s', older],
  ])('reads %s envelope as the same typed error', (_, envelope) => {
    const login = errorFrom(401, envelope(401, 'UNAUTHENTICATED', 'sign in', { reason: 'expired' }));
    expect(login).toBeInstanceOf(LoginRequired);
    expect(login.code).toBe('UNAUTHENTICATED');
    expect(login.message).toContain('sign in');
    expect(login.details).toEqual({ reason: 'expired' });
    expect(errorFrom(421, envelope(421, 'WRONG_NODE', 'ask the leader'))).toBeInstanceOf(WrongNode);
  });

  it('names no code for a body in neither envelope', () => {
    expect(refusalFields('Bad Gateway')).toEqual({});
    expect(refusalFields({ error: 7 })).toEqual({ code: undefined, message: undefined, details: undefined });
    expect(errorFrom(502, '<html>').code).toBe('ERROR');
  });
});
