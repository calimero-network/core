/** A page of a list route: the items after `cursor` (the `next` of the previous page), at most `limit` (1 to {@link MAX_PAGE}). */
export interface PageOptions {
  cursor?: string;
  limit?: number;
}

/** The most items one page answers, and the default (core's `MAX_REPORT_PAGE`). */
export const MAX_PAGE = 100;

/** `?cursor=&limit=` for a list route; `limit` outside 1 to 100 is refused before sending. */
export function pageQuery(page: PageOptions = {}): string {
  const q = new URLSearchParams();
  if (page.cursor !== undefined) q.set('cursor', page.cursor);
  if (page.limit !== undefined) {
    if (!Number.isInteger(page.limit) || page.limit < 1 || page.limit > MAX_PAGE) {
      throw new RangeError(`limit is 1 to ${MAX_PAGE}`);
    }
    q.set('limit', String(page.limit));
  }
  const s = q.toString();
  return s ? `?${s}` : '';
}

/** {@link PageOptions} as a generated route's query, checked as {@link pageQuery} checks them. */
export function pageParams(page: PageOptions): { cursor?: string; limit?: number } {
  pageQuery(page);
  return { cursor: page.cursor, limit: page.limit };
}

/** Every item of a list route, reading pages until one has no `next`; a cursor the node repeats is an error. */
export async function allPages<T>(
  fetchPage: (page: PageOptions) => Promise<{ items: T[]; next: string | null }>,
): Promise<T[]> {
  const items: T[] = [];
  const seen = new Set<string>();
  let cursor: string | undefined;
  for (;;) {
    const page = await fetchPage({ cursor });
    items.push(...page.items);
    if (page.next === null) return items;
    if (seen.has(page.next)) throw new Error(`the node repeated cursor ${page.next} (a node of an older release ignores cursor)`);
    seen.add(page.next);
    cursor = page.next;
  }
}
