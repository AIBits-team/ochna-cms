import { OchnaError } from './errors.js';
import type { Transport } from './http.js';
import { listParams, serializeFilter } from './query.js';
import type {
  BulkTarget,
  FieldName,
  Filter,
  GetQuery,
  ListQuery,
  Page,
  RequestOptions,
  Selected
} from './types.js';

/** Operations on one collection. Obtained from `client.items(name)`. */
export interface ItemsHandle<T extends object, Create extends object, Update extends object> {
  /** List items. `fields` narrows the result type to the selected fields. */
  list<const F extends readonly FieldName<T>[] | undefined = undefined>(
    query?: ListQuery<T, F>,
    options?: RequestOptions
  ): Promise<Selected<T, F>[]>;
  /** Like `list`, but also returns `meta.total_count` (the number of matches ignoring `limit`/`offset`). */
  page<const F extends readonly FieldName<T>[] | undefined = undefined>(
    query?: ListQuery<T, F>,
    options?: RequestOptions
  ): Promise<Page<Selected<T, F>>>;
  /** Fetch one item by id. Rejects with an `OchnaError` (`status` 404) if it does not exist. */
  get<const F extends readonly FieldName<T>[] | undefined = undefined>(
    id: string,
    query?: GetQuery<T, F>,
    options?: RequestOptions
  ): Promise<Selected<T, F>>;
  create(data: Create, options?: RequestOptions): Promise<T>;
  createMany(data: readonly Create[], options?: RequestOptions): Promise<T[]>;
  update(id: string, data: Update, options?: RequestOptions): Promise<T>;
  /** Update every item selected by `{keys}` or `{filter}` and return the updated items. */
  updateMany(target: BulkTarget<T>, data: Update, options?: RequestOptions): Promise<T[]>;
  delete(id: string, options?: RequestOptions): Promise<void>;
  /** Delete every item selected by `{keys}` or `{filter}`. */
  deleteMany(target: BulkTarget<T>, options?: RequestOptions): Promise<void>;
  /** Number of items matching `filter` (all items if omitted). */
  count(filter?: Filter<T>, options?: RequestOptions): Promise<number>;
}

interface Envelope<D> {
  data: D;
  meta?: { total_count?: number };
}

// eslint-disable-next-line @typescript-eslint/no-unnecessary-type-parameters -- the caller picks the payload type
function unwrap<D>(body: unknown): D {
  if (typeof body !== 'object' || body === null || !('data' in body)) {
    throw new OchnaError({
      status: 0,
      code: 'invalid_response',
      message: 'The server response has no `data` member'
    });
  }
  return (body as Envelope<D>).data;
}

function totalCount(body: unknown): number {
  const total = (body as Partial<Envelope<unknown>> | undefined)?.meta?.total_count;
  if (typeof total !== 'number') {
    throw new OchnaError({
      status: 0,
      code: 'invalid_response',
      message: 'The server response has no `meta.total_count`'
    });
  }
  return total;
}

function bulkBody(target: object): Record<string, unknown> {
  const { keys, filter } = target as { keys?: unknown; filter?: unknown };
  if (Array.isArray(keys) && filter === undefined) return { keys: keys as unknown[] };
  if (keys === undefined && typeof filter === 'object' && filter !== null) return { filter };
  throw new TypeError('Bulk operations need exactly one of `keys` (array) or `filter` (object)');
}

function itemPath(base: string, id: string): string {
  if (typeof id !== 'string' || id === '') throw new TypeError('An item id must be a non-empty string');
  return `${base}/${encodeURIComponent(id)}`;
}

export function createItemsHandle<T extends object, Create extends object, Update extends object>(
  transport: Transport,
  collection: string
): ItemsHandle<T, Create, Update> {
  if (typeof collection !== 'string' || collection === '') {
    throw new TypeError('A collection name must be a non-empty string');
  }
  const base = `/items/${encodeURIComponent(collection)}`;

  return {
    async list(query, options) {
      const body = await transport.request<unknown>(
        { method: 'GET', path: base, query: listParams(query) },
        options
      );
      return unwrap(body);
    },

    async page(query, options) {
      const body = await transport.request<unknown>(
        { method: 'GET', path: base, query: listParams(query, 'total_count') },
        options
      );
      return { data: unwrap(body), meta: { total_count: totalCount(body) } };
    },

    async get(id, query, options) {
      const fields = query?.fields;
      const body = await transport.request<unknown>(
        {
          method: 'GET',
          path: itemPath(base, id),
          query: { fields: fields && fields.length > 0 ? fields.join(',') : undefined }
        },
        options
      );
      return unwrap(body);
    },

    async create(data, options) {
      const body = await transport.request<unknown>({ method: 'POST', path: base, body: data }, options);
      return unwrap(body);
    },

    async createMany(data, options) {
      if (data.length === 0) return [];
      const body = await transport.request<unknown>({ method: 'POST', path: base, body: data }, options);
      return unwrap(body);
    },

    async update(id, data, options) {
      const body = await transport.request<unknown>(
        { method: 'PATCH', path: itemPath(base, id), body: data },
        options
      );
      return unwrap(body);
    },

    async updateMany(target, data, options) {
      const selector = bulkBody(target);
      if (Array.isArray(selector.keys) && selector.keys.length === 0) return [];
      const body = await transport.request<unknown>(
        { method: 'PATCH', path: base, body: { ...selector, data } },
        options
      );
      return unwrap(body);
    },

    async delete(id, options) {
      await transport.request<unknown>({ method: 'DELETE', path: itemPath(base, id) }, options);
    },

    async deleteMany(target, options) {
      const selector = bulkBody(target);
      if (Array.isArray(selector.keys) && selector.keys.length === 0) return;
      await transport.request<unknown>({ method: 'DELETE', path: base, body: selector }, options);
    },

    async count(filter, options) {
      const body = await transport.request<unknown>(
        {
          method: 'GET',
          path: base,
          query: {
            fields: 'id',
            filter: serializeFilter(filter),
            limit: 1,
            meta: 'total_count'
          }
        },
        options
      );
      return totalCount(body);
    }
  };
}

