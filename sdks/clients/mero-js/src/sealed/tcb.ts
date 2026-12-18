/** A release's TCB status list is `["uptodate"]` or `["uptodate", "outofdate"]`. Nothing else. */
export function requireTcbList(statuses: string[], source: string): void {
  const strings = statuses.every((status) => typeof status === 'string');
  const listed = new Set(strings ? statuses.map((status) => status.trim().toLowerCase()) : []);
  const known = [...listed].every((status) => status === 'uptodate' || status === 'outofdate');
  if (!strings || !listed.has('uptodate') || !known) {
    throw new Error(
      `${source} allows TCB statuses ${JSON.stringify(statuses)}; only ["uptodate"] or ["uptodate", "outofdate"] is accepted`,
    );
  }
}
