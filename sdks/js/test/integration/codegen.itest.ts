// `ochna codegen` against the live server: the CLI, the generated code compiling under tsc, the
// committed generated file not drifting, generated types matching real rows, and /openapi.json
// agreeing with /schema.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { run, type CliIO } from '../../src/cli/main.js';
import { createClient, generateTypes, parseSchema, type OchnaClient, type SchemaSnapshot } from '../../src/index.js';
import { ARTICLE, NOTE, enabled, sleep, uid, url } from './env.js';
import { adminClient, createApiToken, createUser } from './fixtures.js';

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, '..', '..');
const COMMITTED = join(here, 'e2e.generated.ts');

let admin: OchnaClient;
let dir: string;
let patToken: string;

function cli(args: string[], env: Record<string, string | undefined>, extra: Partial<CliIO> = {}) {
  const out: string[] = [];
  const err: string[] = [];
  const io: Partial<CliIO> = { stdout: (t) => void out.push(t), stderr: (t) => void err.push(t), cwd: dir, env, ...extra };
  return { out, err, done: run(args, io) };
}

/** Compile `files` with the repository's TypeScript, strict, no emit. */
function tsc(files: string[]): { status: number | null; output: string } {
  const res = spawnSync(
    process.execPath,
    [
      join(root, 'node_modules', 'typescript', 'bin', 'tsc'),
      '--noEmit',
      '--strict',
      '--target',
      'ES2022',
      '--module',
      'NodeNext',
      '--moduleResolution',
      'NodeNext',
      '--skipLibCheck',
      '--exactOptionalPropertyTypes',
      '--noUncheckedIndexedAccess',
      ...files
    ],
    { encoding: 'utf8', cwd: dir }
  );
  return { status: res.status, output: res.stdout + res.stderr };
}

/** The part of a generated file that is independent of the schema version. */
const withoutVersion = (text: string) => text.replace(/export (declare )?const OchnaSchemaVersion[^\n]*\n/, '');

function onlyE2e(schema: SchemaSnapshot): SchemaSnapshot {
  return { ...schema, collections: schema.collections.filter((c) => c.name === ARTICLE || c.name === NOTE) };
}

describe.skipIf(!enabled)('ochna codegen against the real server', () => {
  beforeAll(async () => {
    admin = await adminClient();
    dir = mkdtempSync(join(tmpdir(), 'ochna-e2e-codegen-'));
    const me = await admin.auth.me();
    patToken = (await createApiToken(admin, me.id)).token;
  });

  afterAll(() => {
    rmSync(dir, { recursive: true, force: true });
  });

  it('writes the types of GET /schema using an API token, and is a no-op the second time', async () => {
    const env = { OCHNA_URL: url(), OCHNA_TOKEN: patToken };
    const first = cli(['codegen', '--out', 'live.generated.ts'], env);
    expect(await first.done).toBe(0);
    expect(first.err).toEqual([]);
    expect(first.out.join('')).toMatch(/^wrote live\.generated\.ts \(schema version \d+, \d+ collections?\)/);

    const schema = parseSchema(await admin.schema.get());
    const text = readFileSync(join(dir, 'live.generated.ts'), 'utf8');
    // the schema may have moved on (other test files create temporary collections); compare shape only
    expect(text).toContain('export interface E2eArticle {');
    expect(text).toContain('e2e_note: { item: E2eNote; create: E2eNoteCreate; update: E2eNoteUpdate };');
    expect(schema.collections.length).toBeGreaterThanOrEqual(2);

    const second = cli(['codegen', '--out', 'live.generated.ts'], env);
    expect(await second.done).toBe(0);
    expect(second.out.join('')).toMatch(/^(unchanged|wrote) live\.generated\.ts/);
  });

  it('tsc accepts the generated types', async () => {
    const env = { OCHNA_URL: url(), OCHNA_TOKEN: patToken };
    expect(await cli(['codegen', '--out', 'full.generated.ts'], env).done).toBe(0);
    expect(await cli(['codegen', '--out', 'full.d.ts'], env).done).toBe(0);
    writeFileSync(
      join(dir, 'use.ts'),
      [
        "import type { Collections, E2eArticle, E2eArticleCreate } from './full.generated.js';",
        'const row: E2eArticle = null as never;',
        "const create: E2eArticleCreate = { title: 'ok' };",
        '// @ts-expect-error title is required on create',
        'const bad: E2eArticleCreate = {};',
        '// @ts-expect-error unknown field',
        "const bad2: E2eArticleCreate = { title: 'x', nope: 1 };",
        "type Names = keyof Collections;",
        "const n: Names = 'e2e_article';",
        'export { row, create, bad, bad2, n };',
        ''
      ].join('\n')
    );
    const compiled = tsc(['full.generated.ts', 'use.ts']);
    expect(compiled.output).toBe('');
    expect(compiled.status).toBe(0);
    const decl = tsc(['full.d.ts']);
    expect(decl.output).toBe('');
    expect(decl.status).toBe(0);
  });

  it('tsc rejects broken output (the check above is not vacuous)', () => {
    writeFileSync(join(dir, 'broken.ts'), 'export const x: number = "no";\n');
    expect(tsc(['broken.ts']).status).not.toBe(0);
  });

  it('the committed e2e.generated.ts matches what codegen produces for the e2e collections', async () => {
    const schema = onlyE2e(parseSchema(await admin.schema.get()));
    expect(schema.collections.map((c) => c.name)).toEqual([ARTICLE, NOTE]);
    const fresh = generateTypes(schema);
    if (process.env.OCHNA_E2E_UPDATE_GENERATED === '1') writeFileSync(COMMITTED, fresh);
    expect(withoutVersion(readFileSync(COMMITTED, 'utf8'))).toBe(withoutVersion(fresh));
  });

  it('exit codes and messages: 401 without a token, 403 without app access, 1 for an unreachable server', async () => {
    const anon = cli(['codegen', '--out', 'x.ts'], { OCHNA_URL: url() });
    expect(await anon.done).toBe(1);
    expect(anon.err.join('')).toContain('401 unauthenticated');

    const user = await createUser(admin);
    const { token } = await createApiToken(admin, user.id);
    const noApp = cli(['codegen', '--out', 'x.ts'], { OCHNA_URL: url(), OCHNA_TOKEN: token });
    expect(await noApp.done).toBe(1);
    expect(noApp.err.join('')).toContain('403 forbidden');

    const bad = cli(['codegen', '--out', 'x.ts'], { OCHNA_URL: url(), OCHNA_TOKEN: 'garbage' });
    expect(await bad.done).toBe(1);
    expect(bad.err.join('')).toContain('401 token_invalid');

    const down = cli(['codegen', '--out', 'x.ts'], { OCHNA_URL: 'http://127.0.0.1:1' });
    expect(await down.done).toBe(1);
    expect(down.err.join('')).toMatch(/Network request failed/);
  });

  it('--watch rewrites the file when the live schema version changes', async () => {
    const name = `e2e_watch_${uid()}`;
    const ac = new AbortController();
    const watch = cli(['codegen', '--watch', '--interval', '0.2', '--out', 'watch.generated.ts'], { OCHNA_URL: url(), OCHNA_TOKEN: patToken }, { signal: ac.signal });
    try {
      const file = join(dir, 'watch.generated.ts');
      await waitFor(() => readFileSafe(file).includes('export interface E2eArticle'));
      expect(readFileSafe(file)).not.toContain(name);
      await admin.request('POST', '/schema/collections', { body: { name, fields: [{ name: 'label', type: 'string', nullable: false }] } });
      await waitFor(() => readFileSafe(file).includes(`\`${name}\``));
      await admin.request('POST', `/schema/collections/${name}/fields`, { body: { name: 'extra', type: 'integer' } });
      await waitFor(() => readFileSafe(file).includes('extra?: number | null'));
    } finally {
      ac.abort();
      await watch.done;
      await admin.request('DELETE', `/schema/collections/${name}`, { query: { confirm: 'true' } });
    }
    expect(await watch.done).toBe(0);
    expect(watch.out.join('')).toContain('watching');
  });
});

function readFileSafe(path: string): string {
  try {
    return readFileSync(path, 'utf8');
  } catch {
    return '';
  }
}

async function waitFor(predicate: () => boolean, timeoutMs = 10_000): Promise<void> {
  const start = Date.now();
  while (!predicate()) {
    if (Date.now() - start > timeoutMs) throw new Error('timed out waiting for the condition');
    await sleep(50);
  }
}

describe.skipIf(!enabled)('generated types describe what the server really returns', () => {
  beforeAll(async () => {
    admin = await adminClient();
  });

  it('every field of real rows has the JavaScript type the generator promises', async () => {
    const batch = uid();
    await admin.items(ARTICLE).createMany([
      {
        title: 'full',
        slug: `s-${batch}`,
        body: 'b',
        big: 5_000_000_000,
        price: '12.50',
        published: true,
        published_at: '2026-05-06T07:08:09Z',
        ref: crypto.randomUUID(),
        meta: { k: [1] },
        batch
      },
      { title: 'sparse', batch }
    ]);
    const schema = parseSchema(await admin.schema.get());
    const fields = schema.collections.find((c) => c.name === ARTICLE)!.fields;
    const rows = await admin.items(ARTICLE).list({ filter: { batch } });
    expect(rows).toHaveLength(2);
    for (const row of rows) {
      expect(Object.keys(row).sort()).toEqual(['id', 'created_at', 'updated_at', ...fields.map((f) => f.name)].sort());
      for (const field of fields) {
        const value = row[field.name];
        if (value === null) {
          expect(field.nullable, `${field.name} is null but declared NOT NULL`).toBe(true);
          continue;
        }
        switch (field.type) {
          case 'string':
          case 'text':
          case 'decimal':
            expect(typeof value, field.name).toBe('string');
            break;
          case 'uuid':
            expect(value, field.name).toMatch(/^[0-9a-f-]{36}$/);
            break;
          case 'timestamp':
            expect(typeof value).toBe('string');
            expect(Date.parse(value as string), field.name).not.toBeNaN();
            break;
          case 'integer':
            expect(typeof value, field.name).toBe('number');
            break;
          case 'bigint':
            expect(['number', 'string'], field.name).toContain(typeof value);
            break;
          case 'boolean':
            expect(typeof value, field.name).toBe('boolean');
            break;
          case 'json':
            break;
        }
      }
    }
    // a NOT NULL field with a default is optional on create and filled by the server
    const sparse = rows.find((r) => r.title === 'sparse')!;
    expect(sparse).toMatchObject({ views: 0, published: false, status: 'draft' });
  });
});

describe.skipIf(!enabled)('GET /openapi.json agrees with GET /schema', () => {
  interface OpenApi {
    openapi: string;
    'x-ochna-schema-version': number;
    paths: Record<string, Record<string, { operationId?: string; responses: Record<string, unknown> }>>;
    components: { schemas: Record<string, { type: string; properties: Record<string, { type: string | string[]; format?: string }>; required?: string[] }> };
  }
  const typeOf = { string: 'string', text: 'string', uuid: 'string', timestamp: 'string', decimal: 'string', integer: 'integer', bigint: 'integer', boolean: 'boolean' } as const;

  beforeAll(async () => {
    admin = await adminClient();
  });

  it('describes every item route and every field of the e2e collections', async () => {
    const before = parseSchema(await admin.schema.get());
    const doc = await admin.request<OpenApi>('GET', '/openapi.json');
    const after = parseSchema(await admin.schema.get());
    expect(doc.openapi).toMatch(/^3\.1\./);
    expect(doc['x-ochna-schema-version']).toBeGreaterThanOrEqual(before.version);
    expect(doc['x-ochna-schema-version']).toBeLessThanOrEqual(after.version);

    for (const name of [ARTICLE, NOTE]) {
      const fields = after.collections.find((c) => c.name === name)!.fields;
      const list = doc.paths[`/items/${name}`]!;
      expect(Object.keys(list).filter((m) => m !== 'parameters').sort()).toEqual(['delete', 'get', 'patch', 'post']);
      expect(Object.keys(doc.paths[`/items/${name}/{id}`]!).filter((m) => m !== 'parameters').sort()).toEqual(['delete', 'get', 'patch']);

      const item = doc.components.schemas[name]!;
      const create = doc.components.schemas[`${name}Create`]!;
      const update = doc.components.schemas[`${name}Update`]!;
      expect(Object.keys(item.properties).sort()).toEqual(['created_at', 'id', 'updated_at', ...fields.map((f) => f.name)].sort());
      expect(Object.keys(create.properties).sort()).toEqual(fields.map((f) => f.name).sort());
      expect(Object.keys(update.properties).sort()).toEqual(fields.map((f) => f.name).sort());
      // the same required-ness the generator derives: NOT NULL without default
      const requiredOnCreate = fields.filter((f) => !f.nullable && (f.default === null || f.default === undefined)).map((f) => f.name);
      expect([...(create.required ?? [])].sort()).toEqual(requiredOnCreate.sort());
      expect(update.required ?? []).toEqual([]);
      for (const f of fields) {
        const prop = item.properties[f.name]!;
        const base = f.type === 'json' ? undefined : typeOf[f.type];
        if (base !== undefined) {
          expect(prop.type, `${name}.${f.name}`).toEqual(f.nullable ? [base, 'null'] : base);
        }
      }
    }
    for (const path of ['/auth/login', '/auth/refresh', '/auth/logout', '/users/me']) expect(doc.paths[path]).toBeDefined();
    expect(Object.keys(doc.components.schemas)).toEqual(expect.arrayContaining(['Error', 'TokenPair', 'Me']));
  });

  it('is not served to anonymous callers or users without app access, and works with an API token', async () => {
    await expect(createClient({ url: url() }).request('GET', '/openapi.json')).rejects.toMatchObject({ status: 401, code: 'unauthenticated' });
    const user = await createUser(admin);
    await expect(user.client.request('GET', '/openapi.json')).rejects.toMatchObject({ status: 403, code: 'forbidden' });
    const withApp = await createUser(admin, { role: { app_access: true } });
    const { token } = await createApiToken(admin, withApp.id);
    const doc = await createClient({ url: url(), token }).request<OpenApi>('GET', '/openapi.json');
    expect(doc.openapi).toMatch(/^3\.1\./);
  });
});
