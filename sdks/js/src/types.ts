/** Fields every item has, in addition to the fields of its collection. */
export interface SystemFields {
  id: string;
  /** RFC 3339 timestamp. */
  created_at: string;
  /** RFC 3339 timestamp. */
  updated_at: string;
}

export type SystemFieldName = keyof SystemFields;

/**
 * The three shapes of one collection: the item as read, the input of `create`, and the
 * input of `update`. `ochna codegen` emits one of these per collection.
 */
export interface CollectionTypes<
  Item extends object = object,
  Create extends object = object,
  Update extends object = object
> {
  item: Item;
  create: Create;
  update: Update;
}

/**
 * Hand-written shorthand: `Collection<Article>` derives `create` and `update` from the item
 * type (every non-system field optional). Prefer generated types, which know which fields
 * are required on create.
 */
export type Collection<
  Item extends SystemFields,
  Create extends object = Partial<Omit<Item, SystemFieldName>>,
  Update extends object = Partial<Omit<Item, SystemFieldName>>
> = CollectionTypes<Item, Create, Update>;

/** What a collections map must look like: every entry has `item`, `create` and `update`. */
export type CollectionsMap<C> = { [K in keyof C]: CollectionTypes };

/** Item type used when no collections map is given: any field, values unknown. */
export type AnyItem = SystemFields & Record<string, unknown>;

/** Collections map used by `createClient()` without a type argument. */
export type UntypedCollections = Record<
  string,
  CollectionTypes<AnyItem, Record<string, unknown>, Record<string, unknown>>
>;

export type CollectionName<C> = Extract<keyof C, string>;
export type ItemOf<C, K extends keyof C> = C[K] extends { item: infer I extends object } ? I : never;
export type CreateOf<C, K extends keyof C> = C[K] extends { create: infer I extends object } ? I : never;
export type UpdateOf<C, K extends keyof C> = C[K] extends { update: infer I extends object } ? I : never;

/** Dynamic filter variables resolved by the server. They are plain strings on the wire. */
export type DynamicVariable = '$CURRENT_USER' | '$CURRENT_ROLE' | '$NOW';

/** The dynamic variables as constants, for readability: `{owner: variables.currentUser}`. */
export const variables = {
  currentUser: '$CURRENT_USER',
  currentRole: '$CURRENT_ROLE',
  now: '$NOW'
} as const satisfies Record<string, DynamicVariable>;

/** Non-null value type of a field. `unknown` (json) stays `unknown`. */
type Value<T> = unknown extends T ? unknown : NonNullable<T>;

interface EqualityOperators<V> {
  _eq?: V;
  _neq?: V;
  _in?: readonly V[];
  _nin?: readonly V[];
  _null?: boolean;
  _nnull?: boolean;
}

interface OrderOperators<V> {
  _lt?: V;
  _lte?: V;
  _gt?: V;
  _gte?: V;
  /** Inclusive range `[low, high]`. */
  _between?: readonly [V, V];
}

interface StringOperators {
  _contains?: string;
  _icontains?: string;
  _starts_with?: string;
  _istarts_with?: string;
  _ends_with?: string;
  /** `true`: empty string (or null); `false`: neither. */
  _empty?: boolean;
}

/** Operators available for a field whose (non-null) value type is `V`. */
export type Operators<V> = EqualityOperators<V> &
  ([V] extends [string | number] ? OrderOperators<V> : unknown) &
  ([V] extends [string] ? StringOperators : unknown);

/** A field condition: shorthand value (means `_eq`) or an operator object. */
export type FieldFilter<T> = Value<T> | Operators<Value<T>>;

/**
 * Filter over the fields of `T`, mirroring the REST filter language:
 * `{title: {_contains: 'x'}}`, `{title: 'x'}`, `{_and: [...]}`, `{_or: [...]}`, `{_not: {...}}`.
 * Field names and value types are checked against `T`.
 */
export type Filter<T> = { [K in keyof T]?: FieldFilter<T[K]> } & {
  _and?: readonly Filter<T>[];
  _or?: readonly Filter<T>[];
  _not?: Filter<T>;
};

/** Field names of `T` that can be selected, filtered on and sorted by. */
export type FieldName<T> = Extract<keyof T, string>;

/** `'title'` (ascending) or `'-title'` (descending). */
export type SortKey<T> = FieldName<T> | `-${FieldName<T>}`;

/** The item type after `fields` is applied. */
export type Selected<T, F> = F extends readonly []
  ? T
  : F extends readonly (infer K)[]
    ? Pick<T, Extract<K, keyof T>>
    : T;

export interface ListQuery<T, F extends readonly FieldName<T>[] | undefined = undefined> {
  /** Fields to return. Omitted: all fields. */
  fields?: F;
  filter?: Filter<T>;
  /** Sort keys in priority order; a leading `-` sorts descending. */
  sort?: readonly SortKey<T>[];
  /** Page size, 1 to 1000. The server default is 100. */
  limit?: number;
  offset?: number;
}

export interface GetQuery<T, F extends readonly FieldName<T>[] | undefined = undefined> {
  fields?: F;
}

/** One page of a list together with the total number of matching items. */
export interface Page<T> {
  data: T[];
  meta: { total_count: number };
}

/** Select items by id or by filter, for the bulk operations. */
export type BulkTarget<T> =
  | { keys: readonly string[]; filter?: never }
  | { filter: Filter<T>; keys?: never };

/** Per-request options accepted by every method. */
export interface RequestOptions {
  /** Abort the request. The abort reason is thrown unchanged. */
  signal?: AbortSignal;
  /** Overrides the client's `timeout` (milliseconds, `0` disables). */
  timeout?: number;
  /** Extra headers for this request. */
  headers?: Record<string, string>;
}
