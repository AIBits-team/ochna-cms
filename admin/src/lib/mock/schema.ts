/** Migration planning of the mock backend (the phase 0 `operations` of a change response). */
import { FIELD_TYPES, WORKFLOW_FIELDS, type Field, type FieldType, type PlanClass } from '../api/types';

export interface MockOperation {
  kind: string;
  class: PlanClass;
  description: string;
  sql: string[];
}

const SQL_TYPES: Record<FieldType, string> = {
  string: 'varchar(255)',
  text: 'text',
  integer: 'integer',
  bigint: 'bigint',
  boolean: 'boolean',
  decimal: 'numeric',
  timestamp: 'timestamptz',
  uuid: 'uuid',
  json: 'jsonb'
};

export const IDENT = /^[a-z][a-z0-9_]{0,62}$/;
export const COLLECTION_IDENT = /^[a-z][a-z0-9_]{0,60}$/;
const RESERVED = new Set(['id', 'created_at', 'updated_at', 'select', 'table', 'order', 'user', 'group']);

export const q = (name: string) => `"${name}"`;
export const table = (collection: string) => q(`c_${collection}`);

function literal(v: unknown): string {
  return typeof v === 'string' ? `'${v.replace(/'/g, "''")}'` : JSON.stringify(v);
}

function columnSql(f: Field): string {
  return (
    `${q(f.name)} ${SQL_TYPES[f.type]}` +
    `${f.nullable ? '' : ' NOT NULL'}` +
    `${f.default !== null && f.default !== undefined ? ` DEFAULT ${literal(f.default)}` : ''}`
  );
}

export function validateField(f: Field): string | null {
  if (!IDENT.test(f.name)) return `invalid field name '${f.name}': must match [a-z][a-z0-9_]{0,62}`;
  if (RESERVED.has(f.name)) return `field name '${f.name}' is reserved`;
  if (!(FIELD_TYPES as readonly string[]).includes(f.type)) return `unknown field type '${String(f.type)}'`;
  return null;
}

/** An annotation as the server stores it: trimmed, empty means absent. */
export function annotation(raw: unknown): string | undefined {
  return typeof raw === 'string' && raw.trim() !== '' ? raw.trim() : undefined;
}

export function normaliseField(raw: Record<string, unknown>): Field {
  const f: Field = {
    name: String(raw.name ?? ''),
    type: raw.type as FieldType,
    nullable: raw.nullable === undefined ? true : raw.nullable === true,
    unique: raw.unique === true,
    default: raw.default ?? null
  };
  const description = annotation(raw.description);
  const hint = annotation(raw.agent_hint);
  if (description) f.description = description;
  if (hint) f.agent_hint = hint;
  return f;
}

const op = (kind: string, cls: PlanClass, description: string, ...sql: string[]): MockOperation => ({
  kind,
  class: cls,
  description,
  sql
});

export function workflowFields(): Field[] {
  return WORKFLOW_FIELDS.map((name) => normaliseField(name === 'status'
    ? { name, type: 'string', nullable: false, default: 'draft' }
    : { name, type: 'timestamp' }));
}

export function statusIndex(name: string, cls: PlanClass): MockOperation {
  return op('add_index', cls, `index on c_${name}.status`,
    `CREATE INDEX ${q(`c_${name}_status_idx`)} ON ${table(name)} ("status")`);
}

export function planWorkflow(name: string, enable: boolean): MockOperation[] {
  if (!enable) return WORKFLOW_FIELDS.flatMap((field) => planDropField(name, field));
  const operations = workflowFields().flatMap((f) =>
    planAddField(name, f.name === 'status' ? { ...f, default: 'published' } : f));
  operations.push(op('set_default', 'instant', 'Default new items to draft',
    `ALTER TABLE ${table(name)} ALTER COLUMN "status" SET DEFAULT 'draft'`), statusIndex(name, 'rewrite'));
  return operations;
}

export function planCreate(name: string, fields: Field[]): MockOperation[] {
  const t = table(name);
  const plan = [
    op(
      'create_table',
      'instant',
      `create table c_${name}`,
      `CREATE TABLE ${t} (\n  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid(),\n  "created_at" timestamptz NOT NULL DEFAULT now(),\n  "updated_at" timestamptz NOT NULL DEFAULT now()${fields.map((f) => `,\n  ${columnSql(f)}`).join('')}\n)`
    )
  ];
  for (const f of fields.filter((x) => x.unique)) {
    plan.push(op('add_index', 'instant', `unique index on c_${name}.${f.name}`, `CREATE UNIQUE INDEX ${q(`c_${name}_${f.name}_key`)} ON ${t} (${q(f.name)})`));
  }
  // Dev helpers to try the confirmation flow without a real table of data.
  if (name.startsWith('demo_rewrite_')) {
    plan.push(op('alter_column_type', 'rewrite', 'demo: rewrite the table', `ALTER TABLE ${t} SET (fillfactor = 70)`, `VACUUM FULL ${t}`));
  }
  if (name.startsWith('demo_destructive_')) {
    plan.push(op('drop_column', 'destructive', 'demo: drop a legacy column', `ALTER TABLE ${t} DROP COLUMN "legacy"`));
  }
  return plan;
}

export function planAddField(collection: string, f: Field): MockOperation[] {
  const t = table(collection);
  // NOT NULL without a default cannot be added to a table that has rows: classed rewrite.
  const rewrite = !f.nullable && (f.default === null || f.default === undefined);
  const plan = [op('add_column', rewrite ? 'rewrite' : 'instant', `add column c_${collection}.${f.name}`, `ALTER TABLE ${t} ADD COLUMN ${columnSql(f)}`)];
  if (f.unique) plan.push(op('add_index', 'rewrite', `unique index on c_${collection}.${f.name}`, `CREATE UNIQUE INDEX ${q(`c_${collection}_${f.name}_key`)} ON ${t} (${q(f.name)})`));
  return plan;
}

export function planPatchField(collection: string, old: Field, next: Field): MockOperation[] {
  const t = table(collection);
  const plan: MockOperation[] = [];
  if (old.name !== next.name) {
    plan.push(op('rename_column', 'instant', `rename column c_${collection}.${old.name} to ${next.name}`, `ALTER TABLE ${t} RENAME COLUMN ${q(old.name)} TO ${q(next.name)}`));
  }
  if (old.type !== next.type) {
    plan.push(op('alter_column_type', 'rewrite', `change type of ${next.name} to ${next.type}`, `ALTER TABLE ${t} ALTER COLUMN ${q(next.name)} TYPE ${SQL_TYPES[next.type]} USING ${q(next.name)}::${SQL_TYPES[next.type]}`));
  }
  if (old.nullable !== next.nullable) {
    plan.push(
      next.nullable
        ? op('drop_not_null', 'instant', `drop NOT NULL on ${next.name}`, `ALTER TABLE ${t} ALTER COLUMN ${q(next.name)} DROP NOT NULL`)
        : op('set_not_null', 'rewrite', `set NOT NULL on ${next.name}`, `ALTER TABLE ${t} ALTER COLUMN ${q(next.name)} SET NOT NULL`)
    );
  }
  if (old.unique !== next.unique) {
    plan.push(
      next.unique
        ? op('add_index', 'rewrite', `unique index on ${next.name}`, `CREATE UNIQUE INDEX ${q(`c_${collection}_${next.name}_key`)} ON ${t} (${q(next.name)})`)
        : op('drop_index', 'instant', `drop unique index on ${next.name}`, `DROP INDEX ${q(`c_${collection}_${old.name}_key`)}`)
    );
  }
  if (JSON.stringify(old.default) !== JSON.stringify(next.default)) {
    plan.push(
      next.default === null || next.default === undefined
        ? op('set_default', 'instant', `drop default of ${next.name}`, `ALTER TABLE ${t} ALTER COLUMN ${q(next.name)} DROP DEFAULT`)
        : op('set_default', 'instant', `set default of ${next.name}`, `ALTER TABLE ${t} ALTER COLUMN ${q(next.name)} SET DEFAULT ${literal(next.default)}`)
    );
  }
  return plan;
}

export function planDropField(collection: string, name: string): MockOperation[] {
  return [op('drop_column', 'destructive', `drop column c_${collection}.${name}`, `ALTER TABLE ${table(collection)} DROP COLUMN ${q(name)}`)];
}

export function planDropCollection(collection: string): MockOperation[] {
  return [op('drop_table', 'destructive', `drop table c_${collection}`, `DROP TABLE ${table(collection)}`)];
}

export function worstClass(ops: readonly MockOperation[]): PlanClass {
  if (ops.some((o) => o.class === 'destructive')) return 'destructive';
  if (ops.some((o) => o.class === 'rewrite')) return 'rewrite';
  return 'instant';
}
