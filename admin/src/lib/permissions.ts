/** Permission matrix model: pure helpers over the `Permission[]` list of a role. */
import {
  PERMISSION_ACTIONS,
  type Filter,
  type Permission,
  type PermissionAction
} from './api/types';

export { PERMISSION_ACTIONS };

export const ACTION_LABEL: Record<PermissionAction, string> = {
  create: 'Create',
  read: 'Read',
  update: 'Update',
  publish: 'Publish',
  delete: 'Delete'
};

/**
 * Which parts of a permission make sense for an action. `filter` also applies to create:
 * the row a role writes must stay inside the rows it may see (docs/api-phase1.md, write checks).
 */
export const ACTION_FEATURES: Record<
  PermissionAction,
  { fields: boolean; filter: boolean; validation: boolean; presets: boolean }
> = {
  create: { fields: true, filter: true, validation: true, presets: true },
  read: { fields: true, filter: true, validation: false, presets: false },
  update: { fields: true, filter: true, validation: true, presets: true },
  publish: { fields: false, filter: true, validation: false, presets: false },
  delete: { fields: false, filter: true, validation: false, presets: false }
};

export const permKey = (collection: string, action: PermissionAction) => `${collection}:${action}`;

export function newPermission(collection: string, action: PermissionAction): Permission {
  return { collection, action, fields: null, filter: null, validation: null, presets: null };
}

export function findPermission(
  list: readonly Permission[],
  collection: string,
  action: PermissionAction
): Permission | undefined {
  return list.find((p) => p.collection === collection && p.action === action);
}

/** Grant or revoke one cell; granting starts with full field access and no conditions. */
export function setAllowed(
  list: readonly Permission[],
  collection: string,
  action: PermissionAction,
  allowed: boolean
): Permission[] {
  const has = findPermission(list, collection, action);
  if (allowed) return has ? [...list] : [...list, newPermission(collection, action)];
  return list.filter((p) => !(p.collection === collection && p.action === action));
}

/** Replace (or add) the permission for a cell. */
export function putPermission(list: readonly Permission[], perm: Permission): Permission[] {
  const without = list.filter((p) => !(p.collection === perm.collection && p.action === perm.action));
  return [...without, perm];
}

/** Grant/revoke an action on every given collection, keeping existing settings where granted. */
export function setColumn(
  list: readonly Permission[],
  collections: readonly string[],
  action: PermissionAction,
  allowed: boolean
): Permission[] {
  let out = [...list];
  for (const c of collections) out = setAllowed(out, c, action, allowed);
  return out;
}

export function isEmptyObject(v: unknown): boolean {
  return v === null || v === undefined || (typeof v === 'object' && Object.keys(v as object).length === 0);
}

/** Make a permission canonical: empty objects become null; field list order is stable. */
export function normalizePermission(p: Permission): Permission {
  return {
    collection: p.collection,
    action: p.action,
    fields: p.fields === null || p.fields === undefined ? null : [...p.fields],
    filter: isEmptyObject(p.filter) ? null : (p.filter as Filter),
    validation: isEmptyObject(p.validation) ? null : (p.validation as Filter),
    presets: isEmptyObject(p.presets) ? null : (p.presets as Record<string, unknown>)
  };
}

const actionOrder = (a: PermissionAction) => PERMISSION_ACTIONS.indexOf(a);

export function sortPermissions(list: readonly Permission[]): Permission[] {
  return [...list].sort(
    (a, b) => a.collection.localeCompare(b.collection) || actionOrder(a.action) - actionOrder(b.action)
  );
}

/** Short tags describing a cell, e.g. ["3 fields", "row filter"]. */
export function cellTags(p: Permission, action: PermissionAction = p.action): string[] {
  const feat = ACTION_FEATURES[action];
  const tags: string[] = [];
  if (feat.fields) tags.push(p.fields === null ? 'all fields' : `${p.fields.length} ${p.fields.length === 1 ? 'field' : 'fields'}`);
  if (!isEmptyObject(p.filter)) tags.push('row filter');
  if (!isEmptyObject(p.validation)) tags.push('validation');
  if (!isEmptyObject(p.presets)) tags.push('presets');
  return tags;
}

export interface FieldChange {
  what: 'fields' | 'filter' | 'validation' | 'presets';
  from: string;
  to: string;
}

export interface PermissionChange {
  collection: string;
  action: PermissionAction;
  changes: FieldChange[];
}

export interface PermissionDiff {
  added: Permission[];
  removed: Permission[];
  changed: PermissionChange[];
  isEmpty: boolean;
}

const show = (v: unknown): string => (v === null || v === undefined ? 'none' : JSON.stringify(v));
const showFields = (f: string[] | null): string => (f === null ? 'all fields' : f.length ? f.join(', ') : 'no fields');

/** What saving would change, per cell. Order of the lists does not matter. */
export function diffPermissions(before: readonly Permission[], after: readonly Permission[]): PermissionDiff {
  const b = new Map(before.map((p) => [permKey(p.collection, p.action), normalizePermission(p)]));
  const a = new Map(after.map((p) => [permKey(p.collection, p.action), normalizePermission(p)]));
  const added: Permission[] = [];
  const removed: Permission[] = [];
  const changed: PermissionChange[] = [];
  for (const [k, p] of a) {
    const old = b.get(k);
    if (!old) {
      added.push(p);
      continue;
    }
    const changes: FieldChange[] = [];
    const sameFields = JSON.stringify(old.fields === null ? null : [...old.fields].sort()) ===
      JSON.stringify(p.fields === null ? null : [...p.fields].sort());
    if (!sameFields) changes.push({ what: 'fields', from: showFields(old.fields), to: showFields(p.fields) });
    for (const what of ['filter', 'validation', 'presets'] as const) {
      if (JSON.stringify(old[what]) !== JSON.stringify(p[what])) {
        changes.push({ what, from: show(old[what]), to: show(p[what]) });
      }
    }
    if (changes.length) changed.push({ collection: p.collection, action: p.action, changes });
  }
  for (const [k, p] of b) if (!a.has(k)) removed.push(p);
  return {
    added: sortPermissions(added),
    removed: sortPermissions(removed),
    changed: changed.sort(
      (x, y) => x.collection.localeCompare(y.collection) || actionOrder(x.action) - actionOrder(y.action)
    ),
    isEmpty: added.length === 0 && removed.length === 0 && changed.length === 0
  };
}

/** Rows of the matrix: schema collections, plus collections that only appear in the permissions. */
export function matrixRows(
  schemaCollections: readonly string[],
  list: readonly Permission[]
): { name: string; orphan: boolean }[] {
  const known = new Set(schemaCollections);
  const orphans = [...new Set(list.map((p) => p.collection))].filter((c) => !known.has(c)).sort();
  return [
    ...schemaCollections.map((name) => ({ name, orphan: false })),
    ...orphans.map((name) => ({ name, orphan: true }))
  ];
}

/* ------------------------------------------------------------ field list */

/**
 * Add or remove one field from an allow-list. `null` (all fields) turns into an explicit list
 * of every field first, so unticking one box leaves the others allowed.
 */
export function toggleField(
  current: readonly string[] | null,
  all: readonly string[],
  name: string,
  allowed: boolean
): string[] {
  const set = new Set(current ?? all);
  if (allowed) set.add(name);
  else set.delete(name);
  return all.filter((f) => set.has(f)).concat([...set].filter((f) => !all.includes(f)));
}

/** Selecting every known field is the same as "all fields" (and keeps working when fields are added). */
export function normalizeFieldList(list: readonly string[] | null, all: readonly string[]): string[] | null {
  if (list === null) return null;
  return all.length > 0 && all.every((f) => list.includes(f)) && list.every((f) => all.includes(f)) ? null : [...list];
}

/* --------------------------------------------------------------- presets */

export interface PresetRow {
  key: number;
  field: string;
  /** Text as typed: JSON (`5`, `true`, `"x"`, `{"a":1}`) or a bare string (`$CURRENT_USER`, `draft`). */
  value: string;
}

let presetKey = 1;

export function newPresetRow(field = '', value = ''): PresetRow {
  return { key: presetKey++, field, value };
}

export function presetRows(presets: Record<string, unknown> | null | undefined): PresetRow[] {
  return Object.entries(presets ?? {}).map(([field, v]) =>
    newPresetRow(field, typeof v === 'string' ? v : JSON.stringify(v))
  );
}

/** A typed value: valid JSON stays JSON, anything else is a plain string. */
export function parsePresetValue(text: string): unknown {
  const t = text.trim();
  if (t === '') return '';
  try {
    return JSON.parse(t) as unknown;
  } catch {
    return text;
  }
}

export interface PresetsResult {
  presets: Record<string, unknown> | null;
  /** Row key to message. */
  errors: Record<number, string>;
}

export function presetsFromRows(rows: readonly PresetRow[], knownFields: readonly string[]): PresetsResult {
  const presets: Record<string, unknown> = {};
  const errors: Record<number, string> = {};
  for (const r of rows) {
    const name = r.field.trim();
    if (!name && r.value.trim() === '') continue; // an untouched row
    if (!name) errors[r.key] = 'Choose a field';
    else if (!knownFields.includes(name)) errors[r.key] = `Unknown field "${name}"`;
    else if (name in presets) errors[r.key] = `"${name}" is set twice`;
    else presets[name] = parsePresetValue(r.value);
  }
  return { presets: Object.keys(presets).length ? presets : null, errors };
}
