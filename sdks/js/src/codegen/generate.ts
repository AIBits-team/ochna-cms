import type { FieldType, SchemaCollection, SchemaField, SchemaSnapshot } from '../schema.js';
import { assignTypeNames, compareCodePoints, propertyKey } from './names.js';

export interface GenerateOptions {
  /**
   * Emit ambient declarations (`export declare const`) for a `.d.ts` file instead of a
   * `.ts` module. Default `false`.
   */
  declaration?: boolean;
}

/** System fields every item has. They come first in every interface, in this order. */
const SYSTEM_FIELDS: readonly { name: string; type: string; doc: string }[] = [
  { name: 'id', type: 'string', doc: 'UUID, assigned by the server.' },
  { name: 'created_at', type: 'string', doc: 'RFC 3339 timestamp.' },
  { name: 'updated_at', type: 'string', doc: 'RFC 3339 timestamp.' }
];

/** TypeScript type of a field's non-null value. Unknown (future) types degrade to `unknown`. */
export function tsTypeOf(type: FieldType | (string & {})): string {
  switch (type) {
    case 'string':
    case 'text':
    case 'uuid':
    case 'timestamp':
    case 'decimal': // decimals travel as strings to avoid precision loss
      return 'string';
    case 'integer':
      return 'number';
    case 'bigint': // a number when safe, a string otherwise
      return 'number | string';
    case 'boolean':
      return 'boolean';
    default:
      return 'unknown'; // json and anything this version does not know
  }
}

/**
 * Validate and normalise untrusted schema JSON (a `GET /schema` body or a hand-written file).
 * Missing `nullable` means `true` and a missing `unique` means `false`, as on the server.
 * @throws TypeError describing the first problem found.
 */
export function parseSchema(input: unknown): SchemaSnapshot {
  if (!isRecord(input)) throw new TypeError('schema: expected an object');
  const { version, node_id: nodeId, collections } = input;
  if (typeof version !== 'number' || !Number.isSafeInteger(version) || version < 0) {
    throw new TypeError('schema: `version` must be a non-negative integer');
  }
  if (!Array.isArray(collections)) throw new TypeError('schema: `collections` must be an array');

  const seenCollections = new Set<string>();
  const parsed: SchemaCollection[] = (collections as unknown[]).map((c, i) => {
    if (!isRecord(c) || typeof c.name !== 'string' || c.name === '') {
      throw new TypeError(`schema: collections[${i}] needs a non-empty string \`name\``);
    }
    const name = c.name;
    if (seenCollections.has(name)) throw new TypeError(`schema: duplicate collection "${name}"`);
    seenCollections.add(name);
    const rawFields: unknown = c.fields ?? [];
    if (!Array.isArray(rawFields)) throw new TypeError(`schema: "${name}".fields must be an array`);
    const seenFields = new Set<string>();
    const fields: SchemaField[] = (rawFields as unknown[]).map((fl, j) => {
      if (!isRecord(fl) || typeof fl.name !== 'string' || fl.name === '') {
        throw new TypeError(`schema: "${name}".fields[${j}] needs a non-empty string \`name\``);
      }
      if (typeof fl.type !== 'string') {
        throw new TypeError(`schema: field "${name}.${fl.name}" needs a string \`type\``);
      }
      if (seenFields.has(fl.name)) {
        throw new TypeError(`schema: duplicate field "${name}.${fl.name}"`);
      }
      seenFields.add(fl.name);
      return {
        name: fl.name,
        type: fl.type as FieldType,
        nullable: fl.nullable === undefined ? true : fl.nullable === true,
        unique: fl.unique === true,
        default: fl.default ?? null
      };
    });
    const collection: SchemaCollection = { name, fields };
    if (c.mode === 'flex' || c.mode === 'typed') collection.mode = c.mode;
    return collection;
  });

  const snapshot: SchemaSnapshot = { version, collections: parsed };
  if (typeof nodeId === 'string') snapshot.node_id = nodeId;
  return snapshot;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

// One-line JSDoc text. Defaults are JSON; the comment terminator is escaped so a default
// cannot end the comment early.
function jsdoc(indent: string, text: string): string {
  return `${indent}/** ${text.replaceAll('*/', '*\\/').replaceAll(/[\r\n]+/g, ' ')} */`;
}

function fieldDoc(field: SchemaField): string | undefined {
  const parts: string[] = [];
  if (field.unique) parts.push('Unique.');
  if (field.default !== null && field.default !== undefined) {
    parts.push(`Default: ${JSON.stringify(field.default)}.`);
  }
  return parts.length > 0 ? parts.join(' ') : undefined;
}

/**
 * Generate TypeScript for a schema: an interface per collection (`Article`), its create and
 * update inputs (`ArticleCreate`, `ArticleUpdate`), a `Collections` map and the
 * `OchnaSchemaVersion` constant. The output is deterministic: it depends only on the schema
 * content (not on `node_id`, field ids or the order of the input), so diffs stay small.
 */
export function generateTypes(input: SchemaSnapshot, options: GenerateOptions = {}): string {
  const schema = parseSchema(input);
  const collections = [...schema.collections].sort((a, b) => compareCodePoints(a.name, b.name));
  const names = assignTypeNames(collections.map((c) => c.name));

  const out: string[] = [
    '// Generated by `ochna codegen` from the Ochna schema. Do not edit; regenerate instead.',
    ''
  ];

  for (const collection of collections) {
    const typeNames = names.get(collection.name);
    if (!typeNames) throw new Error(`internal: no type name for ${collection.name}`);
    const fields = collection.fields
      .filter((fl) => !SYSTEM_FIELDS.some((s) => s.name === fl.name))
      .sort((a, b) => compareCodePoints(a.name, b.name));

    // Item as read
    const flexNote = collection.mode === 'flex' ? ' Stored in the flex (EAV) database.' : '';
    out.push(jsdoc('', `A row of the \`${collection.name}\` collection.${flexNote}`));
    out.push(`export interface ${typeNames.item} {`);
    for (const s of SYSTEM_FIELDS) {
      out.push(jsdoc('  ', s.doc));
      out.push(`  ${s.name}: ${s.type};`);
    }
    for (const fl of fields) {
      const doc = fieldDoc(fl);
      if (doc) out.push(jsdoc('  ', doc));
      out.push(`  ${propertyKey(fl.name)}: ${valueType(fl)};`);
    }
    out.push('}', '');

    // create: required unless the column can be omitted (nullable, or has a default)
    out.push(jsdoc('', `Input of \`create\` for \`${collection.name}\`.`));
    out.push(`export interface ${typeNames.create} {`);
    for (const fl of fields) {
      const doc = fieldDoc(fl);
      if (doc) out.push(jsdoc('  ', doc));
      const optional = fl.nullable || hasDefault(fl);
      out.push(`  ${propertyKey(fl.name)}${optional ? '?' : ''}: ${valueType(fl)};`);
    }
    out.push('}', '');

    // update: everything optional
    out.push(jsdoc('', `Input of \`update\` for \`${collection.name}\`: any subset of fields.`));
    out.push(`export interface ${typeNames.update} {`);
    for (const fl of fields) {
      out.push(`  ${propertyKey(fl.name)}?: ${valueType(fl)};`);
    }
    out.push('}', '');
  }

  out.push('/** Pass to `createClient<Collections>()` to type items and filters. */');
  if (collections.length === 0) {
    out.push('export type Collections = Record<never, never>;');
  } else {
    out.push('export type Collections = {');
    for (const collection of collections) {
      const t = names.get(collection.name);
      if (!t) continue;
      out.push(
        `  ${propertyKey(collection.name)}: { item: ${t.item}; create: ${t.create}; update: ${t.update} };`
      );
    }
    out.push('};');
  }
  out.push('');

  out.push('/** Version of the schema these types were generated from. */');
  out.push(
    options.declaration
      ? `export declare const OchnaSchemaVersion: ${schema.version};`
      : `export const OchnaSchemaVersion = ${schema.version};`
  );
  out.push('');
  return out.join('\n');
}

function hasDefault(field: SchemaField): boolean {
  return field.default !== null && field.default !== undefined;
}

/** Value type including `| null` for nullable fields (json is already `unknown`). */
function valueType(field: SchemaField): string {
  const base = tsTypeOf(field.type);
  return field.nullable && base !== 'unknown' ? `${base} | null` : base;
}
