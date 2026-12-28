/**
 * A node's refusal, read from either envelope a node answers: the common
 * `{ status, error: '<code>', message, details? }`, or the one nodes released
 * before it refuse with, `{ error: { code, message, details? } }`. A cluster
 * upgrades a node at a time, so each answer is read by its own shape.
 */
export interface RefusalFields {
  code?: string;
  message?: string;
  details?: unknown;
}

/** The code, message and details of a refusal `body`; empty when it is in neither envelope. */
export function refusalFields(body: unknown): RefusalFields {
  if (typeof body !== 'object' || body === null) return {};
  const outer = body as Record<string, unknown>;
  const nested = typeof outer.error === 'object' && outer.error !== null && !Array.isArray(outer.error);
  const source = nested ? (outer.error as Record<string, unknown>) : outer;
  const code = nested ? source.code : outer.error;
  return {
    code: typeof code === 'string' ? code : undefined,
    message: typeof source.message === 'string' ? source.message : undefined,
    details: source.details,
  };
}
