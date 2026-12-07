/**
 * The mock backend's stand-in for `ochna-query`: parses the JSON filter language into an AST
 * (with the same limits and error codes as the server) and evaluates it over in-memory items.
 * Also used to enforce permission row filters and validation rules in the mock.
 */
import type { Filter } from '../api/types';

/** An error with the HTTP status and `error.code` the real server would answer with. */
export class QueryError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly details?: Record<string, unknown>
  ) {
    super(message);
  }
}

export const MAX_DEPTH = 16;
export const MAX_NODES = 500;
export const MAX_IN_VALUES = 1000;

/** Names of the fields and their types; system fields included. */
export type TypeMap = Record<string, string>;

export interface EvalContext {
  userId: string | null;
  roleId: string | null;
  now?: Date;
}

export type Ast =
  | { t: 'and' | 'or'; c: Ast[] }
  | { t: 'not'; c: Ast }
  | { t: 'cond'; field: string; op: string; arg: unknown };

const bad = (message: string) => new QueryError(400, 'invalid_filter', message);

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

/** Parse a filter object; throws QueryError for malformed filters or limit violations. */
export function parseFilter(raw: unknown): Ast {
  let nodes = 0;
  const bump = () => {
    nodes += 1;
    if (nodes > MAX_NODES) {
      throw new QueryError(400, 'too_many_conditions', `filter has more than ${MAX_NODES} conditions`);
    }
  };

  const object = (v: unknown, depth: number): Ast => {
    if (depth > MAX_DEPTH) throw new QueryError(400, 'filter_too_deep', `filter is nested deeper than ${MAX_DEPTH}`);
    if (!isObj(v)) throw bad('a filter must be a JSON object');
    const parts: Ast[] = [];
    for (const [key, val] of Object.entries(v)) {
      if (key.startsWith('_')) {
        bump();
        if (key === '_and' || key === '_or') {
          if (!Array.isArray(val)) throw bad(`'${key}' expects an array of filters`);
          parts.push({ t: key === '_and' ? 'and' : 'or', c: val.map((x) => object(x, depth + 1)) });
        } else if (key === '_not') {
          parts.push({ t: 'not', c: object(val, depth + 1) });
        } else {
          throw new QueryError(400, 'invalid_operator', `unknown logical operator '${key}'`);
        }
      } else if (isObj(val)) {
        if (Object.keys(val).length === 0) throw bad(`field '${key}' has an empty operator object`);
        for (const [op, arg] of Object.entries(val)) {
          bump();
          parts.push(condition(key, op, arg));
        }
      } else if (Array.isArray(val)) {
        throw bad(`field '${key}': shorthand value must not be an array (use _in)`);
      } else {
        bump();
        parts.push(val === null ? { t: 'cond', field: key, op: '_null', arg: true } : { t: 'cond', field: key, op: '_eq', arg: val });
      }
    }
    return parts.length === 1 ? parts[0] : { t: 'and', c: parts };
  };

  const condition = (field: string, op: string, arg: unknown): Ast => {
    const list = () => {
      if (!Array.isArray(arg)) throw bad(`field '${field}': ${op} expects an array`);
      if (arg.length > MAX_IN_VALUES) throw new QueryError(400, 'limit_exceeded', `${op} accepts at most ${MAX_IN_VALUES} values`);
      return arg;
    };
    const bool = () => {
      if (arg === true || arg === 'true') return true;
      if (arg === false || arg === 'false') return false;
      throw bad(`field '${field}': ${op} expects true or false`);
    };
    switch (op) {
      case '_eq':
        return arg === null ? { t: 'cond', field, op: '_null', arg: true } : { t: 'cond', field, op, arg };
      case '_neq':
        return arg === null ? { t: 'cond', field, op: '_nnull', arg: true } : { t: 'cond', field, op, arg };
      case '_lt':
      case '_lte':
      case '_gt':
      case '_gte':
      case '_contains':
      case '_icontains':
      case '_starts_with':
      case '_istarts_with':
      case '_ends_with':
        return { t: 'cond', field, op, arg };
      case '_in':
      case '_nin':
        return { t: 'cond', field, op, arg: list() };
      case '_null':
        return { t: 'cond', field, op: bool() ? '_null' : '_nnull', arg: true };
      case '_nnull':
        return { t: 'cond', field, op: bool() ? '_nnull' : '_null', arg: true };
      case '_empty':
        return { t: 'cond', field, op, arg: bool() };
      case '_between':
        if (!Array.isArray(arg) || arg.length !== 2) throw bad(`field '${field}': _between expects an array of exactly 2 values`);
        return { t: 'cond', field, op, arg };
      default:
        throw new QueryError(400, 'invalid_operator', `unknown operator '${op}' on field '${field}'`);
    }
  };

  return object(raw, 1);
}

/** Field names a filter touches. */
export function filterFieldNames(ast: Ast): string[] {
  if (ast.t === 'cond') return [ast.field];
  if (ast.t === 'not') return filterFieldNames(ast.c);
  return ast.c.flatMap(filterFieldNames);
}

/** Replace $CURRENT_USER, $CURRENT_ROLE and $NOW when the whole value is such a string. */
export function resolveVariable(value: unknown, ctx: EvalContext): unknown {
  if (typeof value !== 'string') return value;
  switch (value) {
    case '$CURRENT_USER':
      if (!ctx.userId) throw new QueryError(403, 'unresolved_variable', '$CURRENT_USER needs a signed-in user');
      return ctx.userId;
    case '$CURRENT_ROLE':
      if (!ctx.roleId) throw new QueryError(403, 'unresolved_variable', '$CURRENT_ROLE needs a user with a role');
      return ctx.roleId;
    case '$NOW':
      return (ctx.now ?? new Date()).toISOString();
    default:
      return value;
  }
}

/** Resolve variables in presets / any JSON value (top-level and one array level deep). */
export function resolveDeep(value: unknown, ctx: EvalContext): unknown {
  if (Array.isArray(value)) return value.map((v) => resolveDeep(v, ctx));
  if (isObj(value)) return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, resolveDeep(v, ctx)]));
  return resolveVariable(value, ctx);
}

const NUMERIC = new Set(['integer', 'bigint', 'decimal']);
const TEXTY = new Set(['string', 'text']);
const ORDERED = new Set(['string', 'text', 'integer', 'bigint', 'decimal', 'timestamp']);

/** Normalise a value for comparison according to the field type. */
function norm(type: string | undefined, v: unknown): unknown {
  if (v === null || v === undefined) return null;
  if (type && NUMERIC.has(type)) {
    const n = Number(v);
    return Number.isNaN(n) ? v : n;
  }
  if (type === 'timestamp' && typeof v === 'string') {
    const t = Date.parse(v);
    return Number.isNaN(t) ? v : t;
  }
  return v;
}

/** Three-way comparison; nulls sort first. */
export function compareValues(a: unknown, b: unknown): number {
  if (a === null || a === undefined) return b === null || b === undefined ? 0 : -1;
  if (b === null || b === undefined) return 1;
  if (typeof a === 'number' && typeof b === 'number') return a - b;
  if (typeof a === 'boolean' && typeof b === 'boolean') return Number(a) - Number(b);
  return String(a) < String(b) ? -1 : String(a) > String(b) ? 1 : 0;
}

function equal(a: unknown, b: unknown): boolean {
  if (a === null || b === null) return false; // SQL: NULL = x is never true
  if (typeof a === 'object' || typeof b === 'object') return JSON.stringify(a) === JSON.stringify(b);
  return compareValues(a, b) === 0;
}

function jsonContains(haystack: unknown, needle: unknown): boolean {
  if (isObj(needle)) {
    return isObj(haystack) && Object.entries(needle).every(([k, v]) => k in haystack && jsonContains(haystack[k], v));
  }
  if (Array.isArray(needle)) {
    return Array.isArray(haystack) && needle.every((n) => haystack.some((h) => jsonContains(h, n)));
  }
  return haystack === needle;
}

function checkOperator(op: string, field: string, type: string): void {
  const ok =
    op === '_eq' || op === '_neq' || op === '_null' || op === '_nnull'
      ? true
      : ['_lt', '_lte', '_gt', '_gte', '_between'].includes(op)
        ? ORDERED.has(type)
        : op === '_in' || op === '_nin'
          ? type !== 'json'
          : op === '_contains'
            ? TEXTY.has(type) || type === 'json'
            : TEXTY.has(type);
  if (!ok) throw new QueryError(400, 'invalid_operator', `operator ${op} is not supported for field '${field}' of type ${type}`);
}

function evalCond(item: Record<string, unknown>, c: Extract<Ast, { t: 'cond' }>, types: TypeMap, ctx: EvalContext): boolean {
  const type = types[c.field];
  const raw = item[c.field];
  const v = norm(type, raw);
  const arg = (x: unknown) => norm(type, resolveVariable(x, ctx));
  const text = (x: unknown): string => {
    const r = resolveVariable(x, ctx);
    if (typeof r !== 'string') throw new QueryError(400, 'invalid_value', `invalid value for field '${c.field}': expected a string`, { field: c.field });
    return r;
  };
  switch (c.op) {
    case '_eq':
      return type === 'json' ? JSON.stringify(raw) === JSON.stringify(c.arg) : equal(v, arg(c.arg));
    case '_neq':
      return type === 'json' ? JSON.stringify(raw) !== JSON.stringify(c.arg) : !equal(v, arg(c.arg));
    case '_lt':
      return v !== null && compareValues(v, arg(c.arg)) < 0;
    case '_lte':
      return v !== null && compareValues(v, arg(c.arg)) <= 0;
    case '_gt':
      return v !== null && compareValues(v, arg(c.arg)) > 0;
    case '_gte':
      return v !== null && compareValues(v, arg(c.arg)) >= 0;
    case '_in':
      return (c.arg as unknown[]).some((x) => equal(v, arg(x)));
    case '_nin':
      return !(c.arg as unknown[]).some((x) => equal(v, arg(x)));
    case '_null':
      return v === null;
    case '_nnull':
      return v !== null;
    case '_empty':
      return ((v === null || v === '') ) === c.arg;
    case '_contains':
      if (type === 'json') return raw !== null && raw !== undefined && jsonContains(raw, c.arg);
      return v !== null && String(v).includes(text(c.arg));
    case '_icontains':
      return v !== null && String(v).toLowerCase().includes(text(c.arg).toLowerCase());
    case '_starts_with':
      return v !== null && String(v).startsWith(text(c.arg));
    case '_istarts_with':
      return v !== null && String(v).toLowerCase().startsWith(text(c.arg).toLowerCase());
    case '_ends_with':
      return v !== null && String(v).endsWith(text(c.arg));
    case '_between': {
      const [lo, hi] = c.arg as unknown[];
      return v !== null && compareValues(v, arg(lo)) >= 0 && compareValues(v, arg(hi)) <= 0;
    }
    default:
      throw new QueryError(400, 'invalid_operator', `unknown operator ${c.op}`);
  }
}

/** Validate field names and operator/type compatibility of a parsed filter against a schema. */
export function checkFilter(ast: Ast, types: TypeMap): void {
  if (ast.t === 'cond') {
    if (!(ast.field in types)) throw new QueryError(422, 'unknown_field', `unknown field '${ast.field}'`);
    checkOperator(ast.op, ast.field, types[ast.field]);
  } else if (ast.t === 'not') checkFilter(ast.c, types);
  else ast.c.forEach((c) => checkFilter(c, types));
}

/** Does `item` satisfy the parsed filter? */
export function matchesAst(item: Record<string, unknown>, ast: Ast, types: TypeMap, ctx: EvalContext): boolean {
  switch (ast.t) {
    case 'and':
      return ast.c.every((c) => matchesAst(item, c, types, ctx));
    case 'or':
      return ast.c.some((c) => matchesAst(item, c, types, ctx));
    case 'not':
      return !matchesAst(item, ast.c, types, ctx);
    case 'cond':
      return evalCond(item, ast, types, ctx);
  }
}

/**
 * Does `item` satisfy `filter`? Throws QueryError for malformed filters, unknown fields,
 * operators that do not fit the field type, and unresolvable variables.
 */
export function matchesFilter(
  item: Record<string, unknown>,
  filter: Filter | null | undefined,
  types: TypeMap,
  ctx: EvalContext = { userId: null, roleId: null }
): boolean {
  if (!filter || Object.keys(filter).length === 0) return true;
  const ast = parseFilter(filter);
  checkFilter(ast, types);
  return matchesAst(item, ast, types, ctx);
}

/** Stable multi-key sort; `-field` is descending. Ties are broken by id. */
export function sortItems<T extends Record<string, unknown>>(
  items: readonly T[],
  sort: readonly string[],
  types: TypeMap
): T[] {
  const keys = sort.map((s) => {
    const desc = s.startsWith('-');
    const field = desc ? s.slice(1) : s;
    if (!(field in types)) throw new QueryError(422, 'unknown_field', `cannot sort by unknown field '${field}'`);
    return { field, desc, type: types[field] };
  });
  return [...items].sort((a, b) => {
    for (const k of keys) {
      const c = compareValues(norm(k.type, a[k.field]), norm(k.type, b[k.field]));
      if (c !== 0) return k.desc ? -c : c;
    }
    return compareValues(a.id, b.id);
  });
}
