/**
 * A release's TCB status list is `["uptodate"]`, or `["uptodate", "outofdate"]` when the
 * release carries a non-blank `tcb_recovery_ack` string (an emergency TCB recovery). Nothing else.
 */
export function requireTcbRecoveryAck(statuses: string[], ack: unknown, source: string): void {
  const strings = statuses.every((status) => typeof status === 'string');
  const listed = new Set(strings ? statuses.map((status) => status.trim().toLowerCase()) : []);
  const acknowledged = typeof ack === 'string' && ack.trim() !== '';
  const known = [...listed].every((status) => status === 'uptodate' || status === 'outofdate');
  if (!strings || !listed.has('uptodate') || !known || (listed.has('outofdate') && !acknowledged)) {
    throw new Error(
      `${source} allows TCB statuses ${JSON.stringify(statuses)}; only ["uptodate"], or with a ` +
        `tcb_recovery_ack ["uptodate", "outofdate"], is accepted`,
    );
  }
}
