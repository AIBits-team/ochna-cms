export type QueryValue = string | number | boolean | undefined;

/**
 * Build a query string (with the leading `?`, or `''` when there is nothing to send).
 * Keys keep insertion order; `undefined` values are skipped. Everything is percent-encoded
 * with `encodeURIComponent` (so spaces are `%20`, never `+`), except that commas stay literal
 * in the comma-separated lists `fields` and `sort`, which keeps URLs readable.
 */
export function buildQueryString(params: Record<string, QueryValue>): string {
  const parts: string[] = [];
  for (const [key, value] of Object.entries(params)) {
    if (value === undefined) continue;
    let encoded = encodeURIComponent(String(value));
    if (key === 'fields' || key === 'sort') encoded = encoded.replace(/%2C/gi, ',');
    parts.push(`${encodeURIComponent(key)}=${encoded}`);
  }
  return parts.length > 0 ? `?${parts.join('&')}` : '';
}

export interface RawListQuery {
  fields?: readonly string[] | undefined;
  filter?: object | undefined;
  sort?: readonly string[] | undefined;
  limit?: number | undefined;
  offset?: number | undefined;
}

function checkCount(name: string, value: number | undefined): number | undefined {
  if (value === undefined) return undefined;
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new RangeError(`${name} must be a non-negative integer, got ${String(value)}`);
  }
  return value;
}

/** Translate a list query into the REST query parameters (`fields`, `filter`, `sort`, ...). */
export function listParams(
  query: RawListQuery = {},
  meta?: 'total_count'
): Record<string, QueryValue> {
  const limit = checkCount('limit', query.limit);
  const offset = checkCount('offset', query.offset);
  return {
    fields: query.fields && query.fields.length > 0 ? query.fields.join(',') : undefined,
    filter: serializeFilter(query.filter),
    sort: query.sort && query.sort.length > 0 ? query.sort.join(',') : undefined,
    limit,
    offset,
    meta
  };
}

/** JSON-encode a filter; an empty filter is omitted. */
export function serializeFilter(filter: object | undefined): string | undefined {
  if (filter === undefined || Object.keys(filter).length === 0) return undefined;
  return JSON.stringify(filter);
}
