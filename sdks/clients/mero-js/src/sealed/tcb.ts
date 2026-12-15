/**
 * A release's TCB status list is `["uptodate"]`, or `["uptodate", "outofdate"]` when the
 * release carries a non-blank `tcb_recovery_ack` string (an emergency TCB recovery). Nothing else.
 */
export function requireTcbRecoveryAck(statuses: string[], ack: unknown, source: string): void {
  const listed = new Set(statuses.map((status) => String(status).trim().toLowerCase()));
  const acknowledged = typeof ack === 'string' && ack.trim() !== '';
  const known = [...listed].every((status) => status === 'uptodate' || status === 'outofdate');
  if (!listed.has('uptodate') || !known || (listed.has('outofdate') && !acknowledged)) {
    throw new Error(
      `${source} allows TCB statuses ${JSON.stringify(statuses)}; only ["uptodate"], or with a ` +
        `tcb_recovery_ack ["uptodate", "outofdate"], is accepted`,
    );
  }
}
