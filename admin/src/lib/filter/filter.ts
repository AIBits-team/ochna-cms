/**
 * The filter language of `ochna-query` and the tree model behind the filter builder UI.
 *
 * JSON form (see crates/ochna-query/src/filter.rs):
 *   {"title": {"_contains": "x"}}                 a condition: field -> {operator: operand}
 *   {"_and": [f, ...]}  {"_or": [f, ...]}         groups
 *   {"_not": f}                                   negation
 *   {"a": {...}, "b": {...}}                      several keys are an implicit AND
 *   "$CURRENT_USER" "$CURRENT_ROLE" "$NOW"        variables, usable as a whole string value
 *
 * The builder works on a tree of `ConditionNode` and `GroupNode` (a group has a combinator and
 * can be negated). Everything the server accepts is representable except unknown operators and
 * operand shapes that make no sense; `filterToTree` returns null for those and the UI falls back
 * to the raw JSON editor, which never loses information.
 */
import type { Collection, FieldType, Filter } from '../api/types';

/** Operators accepted on the wire. */
export const OPERATORS = [
  '_eq',
  '_neq',
  '_lt',
  '_lte',
  '_gt',
  '_gte',
  '_in',
  '_nin',
  '_null',
  '_nnull',
  '_empty',
  '_contains',
  '_icontains',
  '_starts_with',
  '_istarts_with',
  '_ends_with',
  '_between'
] as const;
export type Operator = (typeof OPERATORS)[number];

/**
 * What the builder offers: the wire operators plus `_nempty`, which is sent as
 * `{"_empty": false}` (the wire has no separate operator for it).
 */
export type UiOperator = Operator | '_nempty';

/** How many operand values an operator takes. */
export type Arity = 0 | 1 | 2 | 'list';

export interface OperatorMeta {
  op: UiOperator;
  label: string;
  arity: Arity;
}

export const OPERATOR_META: Record<UiOperator, OperatorMeta> = {
  _eq: { op: '_eq', label: 'equals', arity: 1 },
  _neq: { op: '_neq', label: 'does not equal', arity: 1 },
  _lt: { op: '_lt', label: 'is less than', arity: 1 },
  _lte: { op: '_lte', label: 'is at most', arity: 1 },
  _gt: { op: '_gt', label: 'is greater than', arity: 1 },
  _gte: { op: '_gte', label: 'is at least', arity: 1 },
  _in: { op: '_in', label: 'is one of', arity: 'list' },
  _nin: { op: '_nin', label: 'is none of', arity: 'list' },
  _null: { op: '_null', label: 'is null', arity: 0 },
  _nnull: { op: '_nnull', label: 'is not null', arity: 0 },
  _empty: { op: '_empty', label: 'is empty (null or blank)', arity: 0 },
  _nempty: { op: '_nempty', label: 'is not empty', arity: 0 },
  _contains: { op: '_contains', label: 'contains', arity: 1 },
  _icontains: { op: '_icontains', label: 'contains (ignore case)', arity: 1 },
  _starts_with: { op: '_starts_with', label: 'starts with', arity: 1 },
  _istarts_with: { op: '_istarts_with', label: 'starts with (ignore case)', arity: 1 },
  _ends_with: { op: '_ends_with', label: 'ends with', arity: 1 },
  _between: { op: '_between', label: 'is between', arity: 2 }
};

/** Limits enforced by the server (ochna-query). */
export const MAX_FILTER_DEPTH = 16;
export const MAX_FILTER_CONDITIONS = 500;
export const MAX_IN_VALUES = 1000;

const ORDERED: FieldType[] = ['string', 'text', 'integer', 'bigint', 'decimal', 'timestamp'];
const TEXTY: FieldType[] = ['string', 'text'];

/** Operators that apply to a field type (mirrors `check_operator` in ochna-query), in display order. */
export function operatorsFor(type: FieldType): UiOperator[] {
  const ops: UiOperator[] = ['_eq', '_neq'];
  if (ORDERED.includes(type)) ops.push('_lt', '_lte', '_gt', '_gte', '_between');
  if (type !== 'json') ops.push('_in', '_nin');
  if (TEXTY.includes(type)) {
    ops.push('_contains', '_icontains', '_starts_with', '_istarts_with', '_ends_with');
  } else if (type === 'json') {
    ops.push('_contains');
  }
  ops.push('_null', '_nnull');
  if (TEXTY.includes(type)) ops.push('_empty', '_nempty');
  return ops;
}

/** Variables the backend resolves in filters, validation and presets. */
export const FILTER_VARIABLES = ['$CURRENT_USER', '$CURRENT_ROLE', '$NOW'] as const;

export interface FilterFieldDef {
  name: string;
  type: FieldType;
}

/** System fields plus the collection's own fields. */
export function filterFields(collection: Collection | undefined): FilterFieldDef[] {
  return [
    { name: 'id', type: 'uuid' },
    { name: 'created_at', type: 'timestamp' },
    { name: 'updated_at', type: 'timestamp' },
    ...(collection?.fields.map((f) => ({ name: f.name, type: f.type })) ?? [])
  ];
}

/* ------------------------------------------------------------- tree model */

export interface ConditionNode {
  kind: 'condition';
  /** Stable key for keyed {#each}; not part of the JSON. */
  key: number;
  field: string;
  op: UiOperator;
  /** Operand text as typed: a scalar, a comma separated list (or a JSON array), or JSON for json fields. */
  value: string;
  /** Second operand, only for `_between`. */
  value2: string;
}

export type Combinator = 'and' | 'or';

export interface GroupNode {
  kind: 'group';
  key: number;
  combinator: Combinator;
  /** Wrap the group in `_not`. */
  negate: boolean;
  children: FilterNode[];
}

export type FilterNode = ConditionNode | GroupNode;

let nextKey = 1;

export function newCondition(partial: Partial<Omit<ConditionNode, 'kind' | 'key'>> = {}): ConditionNode {
  return { kind: 'condition', key: nextKey++, field: '', op: '_eq', value: '', value2: '', ...partial };
}

export function newGroup(
  combinator: Combinator = 'and',
  children: FilterNode[] = [],
  negate = false
): GroupNode {
  return { kind: 'group', key: nextKey++, combinator, negate, children };
}

/** An empty root group (matches everything). */
export function emptyRoot(): GroupNode {
  return newGroup('and');
}

const VARIABLE = /^\$[A-Z][A-Z_]*$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function isVariable(text: string): boolean {
  return VARIABLE.test(text.trim());
}

export type Parsed<T> = { ok: true; value: T } | { ok: false; error: string };

/** Turn the text typed for a field of `type` into the JSON operand. */
export function parseScalar(type: FieldType, raw: string): Parsed<unknown> {
  const text = raw.trim();
  if (type !== 'json' && isVariable(text)) return { ok: true, value: text };
  switch (type) {
    case 'string':
    case 'text':
      return { ok: true, value: raw };
    case 'integer':
    case 'bigint': {
      if (!/^[+-]?\d+$/.test(text)) return { ok: false, error: 'Enter a whole number' };
      const n = Number(text);
      return { ok: true, value: Number.isSafeInteger(n) ? n : text.replace(/^\+/, '') };
    }
    case 'decimal':
      return /^[+-]?(\d+(\.\d*)?|\.\d+)$/.test(text)
        ? { ok: true, value: Number(text) }
        : { ok: false, error: 'Enter a number' };
    case 'boolean':
      return text === 'true' || text === 'false'
        ? { ok: true, value: text === 'true' }
        : { ok: false, error: 'Choose true or false' };
    case 'timestamp': {
      const t = Date.parse(text);
      return Number.isNaN(t)
        ? { ok: false, error: 'Enter a date and time, e.g. 2026-01-31T10:00, or $NOW' }
        : { ok: true, value: new Date(t).toISOString() };
    }
    case 'uuid':
      return UUID.test(text) ? { ok: true, value: text } : { ok: false, error: 'Enter a UUID or $CURRENT_USER' };
    case 'json':
      try {
        return { ok: true, value: JSON.parse(text) as unknown };
      } catch {
        return { ok: false, error: 'Enter valid JSON' };
      }
  }
}

/** Split the text of an `_in` / `_nin` operand: a JSON array of scalars, or comma separated values. */
export function splitList(text: string): string[] {
  const t = text.trim();
  if (t.startsWith('[')) {
    try {
      const v: unknown = JSON.parse(t);
      if (Array.isArray(v) && v.every((x) => ['string', 'number', 'boolean'].includes(typeof x))) {
        return v.map(String);
      }
    } catch {
      /* fall through to the comma form */
    }
  }
  return t
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s !== '');
}

/** Inverse of `splitList`: comma form when that is unambiguous, otherwise a JSON array. */
export function joinList(items: readonly string[]): string {
  const ambiguous = items.some((s) => s.includes(',') || s !== s.trim() || s.startsWith('['));
  return ambiguous ? JSON.stringify(items) : items.join(', ');
}

/** Build the `{operator: operand}` object for one condition. */
export function conditionToJson(node: ConditionNode, type: FieldType): Parsed<Filter> {
  const meta = OPERATOR_META[node.op] as OperatorMeta | undefined;
  if (!meta) return { ok: false, error: `Unknown operator ${node.op}` };
  if (!operatorsFor(type).includes(node.op)) {
    return { ok: false, error: `"${meta.label}" does not apply to ${type} fields` };
  }
  switch (meta.arity) {
    case 0:
      if (node.op === '_nempty') return { ok: true, value: { _empty: false } };
      return { ok: true, value: { [node.op]: true } };
    case 1: {
      if (node.value.trim() === '' && !TEXTY.includes(type)) return { ok: false, error: 'Enter a value' };
      const v = parseScalar(type, node.value);
      return v.ok ? { ok: true, value: { [node.op]: v.value } } : v;
    }
    case 2: {
      const a = parseScalar(type, node.value);
      if (!a.ok) return a;
      const b = parseScalar(type, node.value2);
      if (!b.ok) return b;
      return { ok: true, value: { _between: [a.value, b.value] } };
    }
    case 'list': {
      const parts = splitList(node.value);
      if (parts.length === 0) return { ok: false, error: 'Enter at least one value, comma separated' };
      if (parts.length > MAX_IN_VALUES) return { ok: false, error: `At most ${MAX_IN_VALUES} values` };
      const out: unknown[] = [];
      for (const p of parts) {
        const v = parseScalar(type, p);
        if (!v.ok) return v;
        out.push(v.value);
      }
      return { ok: true, value: { [node.op]: out } };
    }
  }
}

export interface TreeResult {
  /** null when nothing valid is left. */
  filter: Filter | null;
  /** Node key to message, for incomplete or invalid conditions (those are left out of `filter`). */
  errors: Record<number, string>;
  /** Number of valid conditions that went into `filter`. */
  conditions: number;
}

/** Convert the builder tree into the JSON filter. Invalid conditions are reported and skipped. */
export function treeToFilter(root: GroupNode, fields: readonly FilterFieldDef[]): TreeResult {
  const errors: Record<number, string> = {};
  let conditions = 0;

  const visit = (node: FilterNode): Filter | null => {
    if (node.kind === 'condition') {
      const def = fields.find((f) => f.name === node.field);
      if (!def) {
        errors[node.key] = node.field ? `Unknown field "${node.field}"` : 'Choose a field';
        return null;
      }
      const c = conditionToJson(node, def.type);
      if (!c.ok) {
        errors[node.key] = c.error;
        return null;
      }
      conditions += 1;
      return { [node.field]: c.value };
    }
    const parts = node.children.map(visit).filter((f): f is Filter => f !== null);
    if (parts.length === 0) return null;
    const joined: Filter = parts.length === 1 ? parts[0] : { [node.combinator === 'and' ? '_and' : '_or']: parts };
    return node.negate ? { _not: joined } : joined;
  };

  return { filter: visit(root), errors, conditions };
}

/* ----------------------------------------------------- JSON -> tree */

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** Operand to editable text. `json` fields keep real JSON text so strings stay distinguishable. */
function operandText(v: unknown, type: FieldType | undefined): string | null {
  if (type === 'json') return JSON.stringify(v);
  if (typeof v === 'string') return v;
  if (typeof v === 'number' || typeof v === 'boolean') return String(v);
  return null;
}

function conditionsOf(field: string, spec: unknown, types: Map<string, FieldType>): FilterNode | null {
  const type = types.get(field);
  if (spec === null) return newCondition({ field, op: '_null' });
  if (!isObject(spec)) {
    if (Array.isArray(spec)) return null;
    const t = operandText(spec, type);
    return t === null ? null : newCondition({ field, op: '_eq', value: t });
  }
  const nodes: ConditionNode[] = [];
  for (const [rawOp, v] of Object.entries(spec)) {
    if (!(OPERATORS as readonly string[]).includes(rawOp)) return null;
    let op: UiOperator = rawOp as Operator;
    const meta = OPERATOR_META[op];
    if ((op === '_eq' || op === '_neq') && v === null) {
      nodes.push(newCondition({ field, op: op === '_eq' ? '_null' : '_nnull' }));
      continue;
    }
    if (meta.arity === 0) {
      if (typeof v !== 'boolean') return null;
      if (!v) {
        // {_null: false} is "not null"; {_empty: false} is "not empty"
        op = op === '_null' ? '_nnull' : op === '_nnull' ? '_null' : '_nempty';
      }
      nodes.push(newCondition({ field, op }));
    } else if (meta.arity === 1) {
      const t = operandText(v, type);
      if (t === null) return null;
      nodes.push(newCondition({ field, op, value: t }));
    } else if (meta.arity === 2) {
      if (!Array.isArray(v) || v.length !== 2) return null;
      const a = operandText(v[0], type);
      const b = operandText(v[1], type);
      if (a === null || b === null) return null;
      nodes.push(newCondition({ field, op, value: a, value2: b }));
    } else {
      if (!Array.isArray(v)) return null;
      const parts = v.map((x) => operandText(x, type));
      if (parts.some((p) => p === null)) return null;
      nodes.push(newCondition({ field, op, value: joinList(parts as string[]) }));
    }
  }
  if (nodes.length === 0) return null; // {} is rejected by the server
  return nodes.length === 1 ? nodes[0] : newGroup('and', nodes);
}

function nodeFromKey(key: string, val: unknown, types: Map<string, FieldType>): FilterNode | null {
  if (key === '_and' || key === '_or') {
    if (!Array.isArray(val)) return null;
    const children: FilterNode[] = [];
    for (const item of val) {
      const n = nodeFromObject(item, types);
      if (!n) return null;
      children.push(n);
    }
    return newGroup(key === '_and' ? 'and' : 'or', children);
  }
  if (key === '_not') {
    const inner = nodeFromObject(val, types);
    if (!inner) return null;
    // {_not: {_or: [...]}} is one negated "or" group; anything else gets wrapped.
    if (inner.kind === 'group' && !inner.negate) return { ...inner, negate: true };
    return newGroup('and', [inner], true);
  }
  if (key.startsWith('_')) return null;
  return conditionsOf(key, val, types);
}

function nodeFromObject(obj: unknown, types: Map<string, FieldType>): FilterNode | null {
  if (!isObject(obj)) return null;
  const entries = Object.entries(obj);
  if (entries.length === 0) return null;
  const nodes: FilterNode[] = [];
  for (const [k, v] of entries) {
    const n = nodeFromKey(k, v, types);
    if (!n) return null;
    nodes.push(n);
  }
  return nodes.length === 1 ? nodes[0] : newGroup('and', nodes);
}

/**
 * Convert a JSON filter into the builder tree. Returns null when it uses constructs the
 * builder cannot show (the caller then keeps the raw JSON). `fields` lets json-typed
 * operands keep their JSON form.
 */
export function filterToTree(
  filter: Filter | null | undefined,
  fields: readonly FilterFieldDef[] = []
): GroupNode | null {
  if (isEmptyFilter(filter)) return emptyRoot();
  const types = new Map(fields.map((f) => [f.name, f.type]));
  const node = nodeFromObject(filter, types);
  if (!node) return null;
  return node.kind === 'group' && !node.negate ? node : newGroup('and', [node]);
}

/* ------------------------------------------------------------- queries */

export function countConditions(node: FilterNode): number {
  return node.kind === 'condition' ? 1 : node.children.reduce((n, c) => n + countConditions(c), 0);
}

/** Nesting depth of the groups of a tree (a lone root group is 1). */
export function groupDepth(node: FilterNode): number {
  if (node.kind === 'condition') return 0;
  return 1 + Math.max(0, ...node.children.map(groupDepth));
}

/** Depth and node count of a JSON filter, measured the way the server does. */
export function measureFilter(filter: unknown): { depth: number; nodes: number } {
  let nodes = 0;
  const visit = (v: unknown, depth: number): number => {
    let deepest = depth;
    if (!isObject(v)) return deepest;
    for (const [k, val] of Object.entries(v)) {
      nodes += 1;
      if (k === '_and' || k === '_or') {
        if (Array.isArray(val)) for (const c of val) deepest = Math.max(deepest, visit(c, depth + 1));
      } else if (k === '_not') {
        deepest = Math.max(deepest, visit(val, depth + 1));
      } else if (isObject(val)) {
        nodes += Object.keys(val).length - 1; // each operator is one node, the first counted above
      }
    }
    return deepest;
  };
  const depth = visit(filter, 1);
  return { depth, nodes };
}

/** A message when the filter exceeds the server's depth / size limits, else null. */
export function filterLimitError(filter: Filter | null | undefined): string | null {
  if (isEmptyFilter(filter)) return null;
  const { depth, nodes } = measureFilter(filter);
  if (depth > MAX_FILTER_DEPTH) return `The filter is nested ${depth} levels deep; the server allows ${MAX_FILTER_DEPTH}.`;
  if (nodes > MAX_FILTER_CONDITIONS) return `The filter has ${nodes} conditions; the server allows ${MAX_FILTER_CONDITIONS}.`;
  return null;
}

/* --------------------------------------------------------- raw JSON */

/** Parse the raw-JSON editor text. Empty text (or `{}`) means "no filter". */
export function parseFilterJson(text: string): Parsed<Filter | null> {
  if (text.trim() === '') return { ok: true, value: null };
  let v: unknown;
  try {
    v = JSON.parse(text);
  } catch (e) {
    return { ok: false, error: e instanceof Error ? e.message : 'Invalid JSON' };
  }
  if (!isObject(v)) return { ok: false, error: 'A filter must be a JSON object' };
  return { ok: true, value: Object.keys(v).length === 0 ? null : (v as Filter) };
}

export function formatFilterJson(filter: Filter | null | undefined): string {
  return filter && Object.keys(filter).length > 0 ? JSON.stringify(filter, null, 2) : '';
}

/* ------------------------------------------------- combining filters */

export function isEmptyFilter(f: Filter | null | undefined): f is null | undefined {
  return !f || Object.keys(f).length === 0;
}

/** AND the non-empty filters together (null when none). */
export function combineFilters(...filters: (Filter | null | undefined)[]): Filter | null {
  const list = filters.filter((f): f is Filter => !isEmptyFilter(f));
  if (list.length === 0) return null;
  if (list.length === 1) return list[0];
  return { _and: list };
}

/** `_icontains` on every given field, OR-ed. Null for an empty term or no fields. */
export function searchFilter(term: string, fieldNames: readonly string[]): Filter | null {
  const t = term.trim();
  if (!t || fieldNames.length === 0) return null;
  const conds = fieldNames.map((f) => ({ [f]: { _icontains: t } }));
  return conds.length === 1 ? conds[0] : { _or: conds };
}

/** Names of the fields a text search covers (string and text types). */
export function searchableFields(collection: Collection | undefined): string[] {
  return collection?.fields.filter((f) => f.type === 'string' || f.type === 'text').map((f) => f.name) ?? [];
}
