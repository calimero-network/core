/** Refuse a TCB list beyond `uptodate` that the release does not acknowledge as a recovery. */
export function requireTcbRecoveryAcknowledgement(
  statuses: string[],
  acknowledged: boolean | undefined,
  source: string,
): void {
  if (acknowledged !== true && statuses.some((status) => String(status).trim().toLowerCase() !== 'uptodate')) {
    throw new Error(
      `${source} allows TCB statuses ${JSON.stringify(statuses)} without tcb_recovery_acknowledged; ` +
        `only ["uptodate"] is accepted otherwise`,
    );
  }
}
