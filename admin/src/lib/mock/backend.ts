/**
 * In-memory fake of the Ochna backend (phase 0 contract), exposed as a
 * fetch-compatible function so the real API client runs unchanged against it.
 *
 * Dev conveniences (documented in README):
 *  - collection names starting with `demo_rewrite_` get an extra rewrite step
 *  - collection names starting with `demo_destructive_` get a destructive step
 */
import { FIELD_TYPES, type Collection, type Field, type PlanClass, type PlanStep } from '../api/types';

interface MockState {
  version: number;
  nodeId: string;
  collections: Collection[];
}

const SQL_TYPES: Record<string, string> = {
  string: 'VARCHAR(255)',
  text: 'TEXT',
  integer: 'INTEGER',
  bigint: 'BIGINT',
  boolean: 'BOOLEAN',
  decimal: 'NUMERIC(20, 6)',
  timestamp: 'TIMESTAMPTZ',
  uuid: 'UUID',
  json: 'JSONB'
};

const IDENT = /^[a-z][a-z0-9_]*$/;

function initialState(): MockState {
  return {
    version: 1,
    nodeId: 'mock-node-1',
    collections: [
      {
        name: 'articles',
        fields: [
          { name: 'title', type: 'string', nullable: false, unique: false, default: null },
          { name: 'slug', type: 'string', nullable: false, unique: true, default: null },
          { name: 'body', type: 'text', nullable: true, unique: false, default: null },
          { name: 'published_at', type: 'timestamp', nullable: true, unique: false, default: null }
        ]
      }
    ]
  };
}

let state: MockState = initialState();
/** Artificial latency in ms; tests set it to 0. */
let latencyMs = 60;

export function resetMockBackend(opts: { latencyMs?: number } = {}): void {
  state = initialState();
  latencyMs = opts.latencyMs ?? 60;
}

/** Simulates another node/user changing the schema: bumps the version. */
export function simulateRemoteChange(): number {
  state.version += 1;
  return state.version;
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' }
  });
}

function fieldSql(f: Field): string {
  return `${f.name} ${SQL_TYPES[f.type]}${f.nullable ? '' : ' NOT NULL'}${f.unique ? ' UNIQUE' : ''}`;
}

function normaliseField(raw: Record<string, unknown>): Field {
  return {
    name: String(raw.name ?? ''),
    type: raw.type as Field['type'],
    nullable: raw.nullable === true,
    unique: raw.unique === true,
    default: raw.default ?? null
  };
}

function validateField(f: Field): string | null {
  if (!IDENT.test(f.name)) return `invalid field name "${f.name}"`;
  if (!(FIELD_TYPES as readonly string[]).includes(f.type)) return `unknown field type "${f.type}"`;
  return null;
}

function step(op: string, sql: string, cls: PlanClass): PlanStep {
  return { op, sql, class: cls };
}

function planCreate(name: string, fields: Field[]): PlanStep[] {
  const plan: PlanStep[] = [
    step(
      'create_table',
      `CREATE TABLE ${name} (\n  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),\n  ${fields.map(fieldSql).join(',\n  ')}\n)`,
      'instant'
    )
  ];
  for (const f of fields.filter((f) => f.unique)) {
    plan.push(step('create_unique_index', `CREATE UNIQUE INDEX ${name}_${f.name}_key ON ${name} (${f.name})`, 'instant'));
  }
  if (name.startsWith('demo_rewrite_')) {
    plan.push(step('rewrite_demo', `ALTER TABLE ${name} SET (fillfactor = 70); VACUUM FULL ${name}`, 'rewrite'));
  }
  if (name.startsWith('demo_destructive_')) {
    plan.push(step('drop_demo', `DROP TABLE IF EXISTS ${name}_legacy CASCADE`, 'destructive'));
  }
  return plan;
}

function planAddField(table: string, f: Field): PlanStep[] {
  // NOT NULL without a default forces a table rewrite; otherwise it is metadata only.
  const rewrite = !f.nullable && f.default === null;
  const plan = [
    step(
      'add_column',
      `ALTER TABLE ${table} ADD COLUMN ${fieldSql(f)}`,
      rewrite ? 'rewrite' : 'instant'
    )
  ];
  if (f.unique) {
    plan.push(step('create_unique_index', `CREATE UNIQUE INDEX ${table}_${f.name}_key ON ${table} (${f.name})`, 'instant'));
  }
  return plan;
}

const needsConfirm = (plan: PlanStep[]) => plan.some((s) => s.class !== 'instant');

function readBody(init?: RequestInit): Record<string, unknown> | null {
  if (typeof init?.body !== 'string' || init.body === '') return {};
  try {
    const v: unknown = JSON.parse(init.body);
    return typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

function handle(method: string, url: URL, init?: RequestInit): Response {
  const path = url.pathname.replace(/\/+$/, '') || '/';
  const dryRun = url.searchParams.get('dry_run') === 'true';

  if (method === 'GET' && path === '/health') return json(200, { status: 'ok' });

  if (method === 'GET' && path === '/schema') {
    return json(200, { version: state.version, node_id: state.nodeId, collections: state.collections });
  }

  const body = readBody(init);
  if (body === null && method !== 'GET') return json(400, { error: 'request body must be a JSON object' });

  if (method === 'POST' && path === '/schema/collections') {
    const name = String(body?.name ?? '');
    if (!IDENT.test(name)) return json(422, { error: `invalid collection name "${name}"` });
    if (state.collections.some((c) => c.name === name)) {
      return json(409, { error: `collection "${name}" already exists` });
    }
    if (!Array.isArray(body?.fields) || body.fields.length === 0) {
      return json(422, { error: 'at least one field is required' });
    }
    const fields = (body.fields as Record<string, unknown>[]).map(normaliseField);
    const seen = new Set<string>();
    for (const f of fields) {
      const err = validateField(f) ?? (seen.has(f.name) ? `duplicate field "${f.name}"` : null);
      if (err) return json(422, { error: err });
      seen.add(f.name);
    }
    const plan = planCreate(name, fields);
    if (dryRun) return json(200, { version: state.version, plan });
    if (needsConfirm(plan) && body.confirm !== true) {
      return json(409, { error: 'confirmation required', plan });
    }
    state.collections.push({ name, fields });
    state.version += 1;
    return json(201, { version: state.version, plan });
  }

  const fieldsMatch = /^\/schema\/collections\/([^/]+)\/fields$/.exec(path);
  if (method === 'POST' && fieldsMatch) {
    const col = state.collections.find((c) => c.name === decodeURIComponent(fieldsMatch[1]));
    if (!col) return json(404, { error: 'collection not found' });
    const field = normaliseField(body ?? {});
    const err = validateField(field) ?? (col.fields.some((f) => f.name === field.name) ? `field "${field.name}" already exists` : null);
    if (err) return json(422, { error: err });
    const plan = planAddField(col.name, field);
    if (dryRun) return json(200, { version: state.version, plan });
    if (needsConfirm(plan) && body?.confirm !== true) return json(409, { error: 'confirmation required', plan });
    col.fields.push(field);
    state.version += 1;
    return json(200, { version: state.version, plan });
  }

  const colMatch = /^\/schema\/collections\/([^/]+)$/.exec(path);
  if (method === 'DELETE' && colMatch) {
    const name = decodeURIComponent(colMatch[1]);
    const idx = state.collections.findIndex((c) => c.name === name);
    if (idx < 0) return json(404, { error: 'collection not found' });
    const plan = [step('drop_table', `DROP TABLE ${name}`, 'destructive')];
    if (body?.confirm !== true) return json(409, { error: 'confirmation required', plan });
    state.collections.splice(idx, 1);
    state.version += 1;
    return json(200, { version: state.version, plan });
  }

  return json(404, { error: `no route for ${method} ${path}` });
}

/** fetch-compatible entry point. */
export async function fakeBackendFetch(input: string, init?: RequestInit): Promise<Response> {
  if (latencyMs > 0) await new Promise((r) => setTimeout(r, latencyMs));
  return handle((init?.method ?? 'GET').toUpperCase(), new URL(input), init);
}
