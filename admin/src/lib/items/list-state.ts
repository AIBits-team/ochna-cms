/** Sorting, pagination and URL-state logic of the content list view (pure functions). */
import {
  combineFilters,
  filterFields,
  parseFilterJson,
  searchFilter,
  searchableFields
} from '../filter/filter';
import type { Collection, Filter, ListOptions } from '../api/types';

export interface SortKey {
  field: string;
  desc: boolean;
}

/** The order used when the user has not chosen one. */
export const DEFAULT_SORT: SortKey[] = [{ field: 'created_at', desc: true }];

export function parseSort(param: string | null | undefined): SortKey[] {
  if (!param) return [];
  const out: SortKey[] = [];
  for (const part of param.split(',')) {
    const t = part.trim();
    if (!t) continue;
    const desc = t.startsWith('-');
    const field = desc ? t.slice(1) : t;
    if (/^[a-z_][a-z0-9_]*$/.test(field) && !out.some((k) => k.field === field)) out.push({ field, desc });
  }
  return out;
}

/** `title,-created_at` */
export function formatSort(keys: readonly SortKey[]): string {
  return keys.map((k) => (k.desc ? '-' : '') + k.field).join(',');
}

/** The sort sent to the API: the user's choice or the default. */
export function effectiveSort(keys: readonly SortKey[]): string[] {
  return (keys.length > 0 ? keys : DEFAULT_SORT).map((k) => (k.desc ? '-' : '') + k.field);
}

export type Direction = 'asc' | 'desc' | 'none';

export function sortDirection(keys: readonly SortKey[], field: string): Direction {
  const k = keys.find((x) => x.field === field);
  return k ? (k.desc ? 'desc' : 'asc') : 'none';
}

/**
 * Header click: none -> ascending -> descending -> none. Plain click replaces the
 * sort with this single column; `additive` (shift-click) keeps the other keys.
 */
export function nextSort(keys: readonly SortKey[], field: string, additive = false): SortKey[] {
  const dir = sortDirection(keys, field);
  const others = additive ? keys.filter((k) => k.field !== field) : [];
  if (dir === 'none') return [...others, { field, desc: false }];
  if (dir === 'asc') return additive ? keys.map((k) => (k.field === field ? { ...k, desc: true } : k)) : [{ field, desc: true }];
  return others; // desc -> none
}

/* ----------------------------------------------------------- paging */

export const PAGE_SIZES = [10, 25, 50, 100] as const;
export const DEFAULT_PAGE_SIZE = 25;

export function offsetFor(page: number, size: number): number {
  return (Math.max(1, page) - 1) * size;
}

export function pageCount(total: number, size: number): number {
  return Math.max(1, Math.ceil(total / size));
}

/** Keep `page` inside [1, pageCount]. */
export function clampPage(page: number, total: number, size: number): number {
  return Math.min(Math.max(1, page), pageCount(total, size));
}

/** Page numbers to show, with '…' gaps: always first, last and a window around the current. */
export function pageWindow(page: number, count: number, around = 1): (number | '…')[] {
  const wanted = new Set<number>([1, count]);
  for (let p = page - around; p <= page + around; p++) if (p >= 1 && p <= count) wanted.add(p);
  const sorted = [...wanted].sort((a, b) => a - b);
  const out: (number | '…')[] = [];
  let prev = 0;
  for (const p of sorted) {
    if (p - prev === 2) out.push(prev + 1);
    else if (p - prev > 2) out.push('…');
    out.push(p);
    prev = p;
  }
  return out;
}

/** "26–50 of 120" */
export function rangeLabel(page: number, size: number, total: number, shown: number): string {
  if (total === 0 || shown === 0) return '0 items';
  const from = offsetFor(page, size) + 1;
  return `${from}–${from + shown - 1} of ${total}`;
}

/* -------------------------------------------------------- URL state */

export interface ListQuery {
  page: number;
  size: number;
  sort: SortKey[];
  /** Free text search over string fields. */
  q: string;
  /** Builder / raw JSON filter. */
  filter: Filter | null;
}

function posInt(v: string | null, fallback: number): number {
  const n = Number(v);
  return v !== null && Number.isInteger(n) && n > 0 ? n : fallback;
}

export function parseListQuery(params: Pick<URLSearchParams, 'get'>): ListQuery {
  const size = posInt(params.get('size'), DEFAULT_PAGE_SIZE);
  const f = params.get('filter');
  const parsed = f ? parseFilterJson(f) : null;
  return {
    page: posInt(params.get('page'), 1),
    size: (PAGE_SIZES as readonly number[]).includes(size) ? size : DEFAULT_PAGE_SIZE,
    sort: parseSort(params.get('sort')),
    q: params.get('q') ?? '',
    filter: parsed?.ok ? parsed.value : null
  };
}

/** Serialise, omitting defaults so URLs stay short. */
export function listQueryToParams(q: ListQuery): URLSearchParams {
  const p = new URLSearchParams();
  if (q.page > 1) p.set('page', String(q.page));
  if (q.size !== DEFAULT_PAGE_SIZE) p.set('size', String(q.size));
  if (q.sort.length) p.set('sort', formatSort(q.sort));
  if (q.q.trim()) p.set('q', q.q.trim());
  if (q.filter && Object.keys(q.filter).length > 0) p.set('filter', JSON.stringify(q.filter));
  return p;
}

/**
 * The `GET /items/{c}` options for a list view. `columns` null means "everything the role may
 * read" (`fields=*`); otherwise only those columns plus `id`, which rows are keyed and linked by.
 */
export function buildListOptions(
  q: ListQuery,
  collection: Collection | undefined,
  columns: readonly string[] | null,
  /** Text fields the role may not read: the server refuses to filter on them, so search skips them. */
  unreadable: readonly string[] = []
): ListOptions {
  const fields = columns ? ['id', ...columns.filter((c) => c !== 'id')] : ['*'];
  return {
    fields,
    filter: combineFilters(searchFilter(q.q, searchableFields(collection).filter((f) => !unreadable.includes(f))), q.filter),
    sort: effectiveSort(q.sort),
    limit: q.size,
    offset: offsetFor(q.page, q.size),
    totalCount: true
  };
}

/* ---------------------------------------------------------- columns */

export interface ColumnDef {
  name: string;
  type: string;
  system: boolean;
}

/** The collection's own fields first, then the system columns. */
export function allColumns(collection: Collection | undefined): ColumnDef[] {
  const defs = filterFields(collection).map((f) => ({
    name: f.name,
    type: f.type as string,
    system: ['id', 'created_at', 'updated_at'].includes(f.name)
  }));
  return [...defs.filter((c) => !c.system), ...defs.filter((c) => c.system)];
}

/** First few user fields plus the creation time. */
export function defaultColumns(collection: Collection | undefined, max = 5): string[] {
  const own = collection?.fields.slice(0, max).map((f) => f.name) ?? [];
  return [...own, 'created_at'];
}

/** Drop unknown names (renamed/deleted fields) from a stored selection; fall back to defaults. */
export function sanitizeColumns(saved: unknown, collection: Collection | undefined): string[] {
  const known = new Set(allColumns(collection).map((c) => c.name));
  const list = Array.isArray(saved) ? saved.filter((n): n is string => typeof n === 'string' && known.has(n)) : [];
  return list.length > 0 ? list : defaultColumns(collection);
}

/** Order the chosen columns the way the collection defines them. */
export function orderColumns(selected: readonly string[], collection: Collection | undefined): string[] {
  const set = new Set(selected);
  return allColumns(collection)
    .map((c) => c.name)
    .filter((n) => set.has(n));
}
