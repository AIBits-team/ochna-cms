/* eslint-disable @typescript-eslint/no-explicit-any -- the loose default (`any`) is what lets `f` work with or without a collection context */
import type { FieldName, Filter, Operators } from './types.js';

type Value<T> = unknown extends T ? unknown : NonNullable<T>;

/** The value an operator takes for a field of type `V` (`never` if the operator does not apply). */
export type OperatorValue<V, Op extends string> =
  unknown extends V // any, unknown (json fields, untyped collections): nothing to check
    ? any
    : Op extends keyof Operators<Value<V>>
      ? NonNullable<Operators<Value<V>>[Op]>
      : never;

// No `false` here: with it TypeScript can no longer infer the item type through nested calls.
type Maybe<T> = T | undefined | null;

/**
 * Filter builders. Each returns a plain JSON-serialisable filter object.
 *
 * Used where a `Filter<Item>` is expected (for example `items('articles').list({filter: ...})`,
 * or `const flt: Filter<Article> = f.eq(...)`) the field names and value types are checked
 * against the item type, inferred from that context. Without a context they are unchecked.
 * Pass the type explicitly to check a standalone filter: `f.eq<Article, 'title'>('title', 'x')`.
 */
export interface FilterBuilders {
  /** `{field: {_eq: value}}` */
  eq<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_eq'>
  ): Filter<T>;
  neq<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_neq'>
  ): Filter<T>;
  lt<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_lt'>
  ): Filter<T>;
  lte<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_lte'>
  ): Filter<T>;
  gt<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_gt'>
  ): Filter<T>;
  gte<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_gte'>
  ): Filter<T>;
  in<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    values: OperatorValue<T[K], '_in'>
  ): Filter<T>;
  nin<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    values: OperatorValue<T[K], '_nin'>
  ): Filter<T>;
  /** `{field: {_null: true}}` (or `false`). */
  isNull<T = any, K extends FieldName<T> = FieldName<T>>(field: K, value?: boolean): Filter<T>;
  /** `{field: {_nnull: true}}` (or `false`). */
  notNull<T = any, K extends FieldName<T> = FieldName<T>>(field: K, value?: boolean): Filter<T>;
  contains<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_contains'>
  ): Filter<T>;
  icontains<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_icontains'>
  ): Filter<T>;
  startsWith<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_starts_with'>
  ): Filter<T>;
  istartsWith<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_istarts_with'>
  ): Filter<T>;
  endsWith<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    value: OperatorValue<T[K], '_ends_with'>
  ): Filter<T>;
  /** Inclusive range. */
  between<T = any, K extends FieldName<T> = FieldName<T>>(
    field: K,
    low: OperatorValue<T[K], '_between'> extends readonly [infer V, unknown] ? V : never,
    high: OperatorValue<T[K], '_between'> extends readonly [unknown, infer V] ? V : never
  ): Filter<T>;
  empty<T = any, K extends FieldName<T> = FieldName<T>>(field: K, value?: boolean): Filter<T>;
  /** `{_and: [...]}`. `undefined` and `null` arguments are skipped, so conditions can be added with `cond ? f.eq(...) : undefined`. */
  and<T = any>(...filters: Maybe<Filter<NoInfer<T>>>[]): Filter<T>;
  /** `{_or: [...]}`. `undefined` and `null` arguments are skipped. */
  or<T = any>(...filters: Maybe<Filter<NoInfer<T>>>[]): Filter<T>;
  /** `{_not: {...}}` */
  not<T = any>(filter: Filter<NoInfer<T>>): Filter<T>;
}

function cond(field: string, op: string, value: unknown): any {
  return { [field]: { [op]: value } };
}

function present<T>(filters: readonly Maybe<T>[]): T[] {
  return filters.filter((x): x is T => x !== undefined && x !== null && (x as unknown) !== false);
}

export const f: FilterBuilders = {
  eq: (field, value) => cond(field, '_eq', value),
  neq: (field, value) => cond(field, '_neq', value),
  lt: (field, value) => cond(field, '_lt', value),
  lte: (field, value) => cond(field, '_lte', value),
  gt: (field, value) => cond(field, '_gt', value),
  gte: (field, value) => cond(field, '_gte', value),
  in: (field, values) => cond(field, '_in', values),
  nin: (field, values) => cond(field, '_nin', values),
  isNull: (field, value = true) => cond(field, '_null', value),
  notNull: (field, value = true) => cond(field, '_nnull', value),
  contains: (field, value) => cond(field, '_contains', value),
  icontains: (field, value) => cond(field, '_icontains', value),
  startsWith: (field, value) => cond(field, '_starts_with', value),
  istartsWith: (field, value) => cond(field, '_istarts_with', value),
  endsWith: (field, value) => cond(field, '_ends_with', value),
  between: (field, low, high) => cond(field, '_between', [low, high]),
  empty: (field, value = true) => cond(field, '_empty', value),
  and: (...filters) => ({ _and: present(filters) }),
  or: (...filters) => ({ _or: present(filters) }),
  not: (filter) => ({ _not: filter })
};
