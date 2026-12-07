import { mkdtempSync, readFileSync, rmSync, existsSync, writeFileSync, utimesSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { run, type CliIO } from '../src/cli/main.js';
import { generateTypes, type SchemaSnapshot } from '../src/index.js';
import { VERSION } from '../src/version.js';
import pkg from '../package.json' with { type: 'json' };
import { mockFetch, tick } from './helpers.js';

const schemaV = (version: number, extra: string[] = []): SchemaSnapshot => ({
  version,
  node_id: 'n',
  collections: [
    {
      name: 'articles',
      fields: [
        { name: 'title', type: 'string', nullable: false, unique: false, default: null },
        ...extra.map((name) => ({ name, type: 'text' as const, nullable: true, unique: false, default: null }))
      ]
    }
  ]
});

let dir: string;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), 'ochna-cli-'));
});
afterEach(() => {
  rmSync(dir, { recursive: true, force: true });
});

function harness(io: Partial<CliIO> = {}) {
  const out: string[] = [];
  const err: string[] = [];
  const full: Partial<CliIO> = {
    stdout: (t) => void out.push(t),
    stderr: (t) => void err.push(t),
    cwd: dir,
    env: {},
    ...io
  };
  return { out, err, io: full };
}

describe('ochna codegen', () => {
  it('fetches the schema (with the token) and writes the output file', async () => {
    const mock = mockFetch(() => ({ body: schemaV(3) }));
    const h = harness({ fetch: mock.fetch });
    const code = await run(['codegen', '--url', 'http://localhost:8080', '--token', 'secret', '--out', 'src/gen/ochna.generated.ts'], h.io);
    expect(code).toBe(0);
    expect(mock.calls).toHaveLength(1);
    expect(mock.calls[0]).toMatchObject({ method: 'GET', path: '/schema' });
    expect(mock.calls[0]!.headers.authorization).toBe('Bearer secret');
    const text = readFileSync(join(dir, 'src/gen/ochna.generated.ts'), 'utf8');
    expect(text).toBe(generateTypes(schemaV(3)));
    expect(h.out.join('')).toContain('wrote src/gen/ochna.generated.ts (schema version 3, 1 collection)');
  });

  it('reads URL and token from the environment', async () => {
    const mock = mockFetch(() => ({ body: schemaV(1) }));
    const h = harness({ fetch: mock.fetch, env: { OCHNA_URL: 'http://env.test', OCHNA_TOKEN: 'envtok' } });
    expect(await run(['codegen'], h.io)).toBe(0);
    expect(mock.calls[0]!.url).toBe('http://env.test/schema');
    expect(mock.calls[0]!.headers.authorization).toBe('Bearer envtok');
    expect(existsSync(join(dir, 'ochna.generated.ts'))).toBe(true);
  });

  it('writes declarations for a .d.ts output', async () => {
    const mock = mockFetch(() => ({ body: schemaV(5) }));
    const h = harness({ fetch: mock.fetch });
    await run(['codegen', '--url', 'http://x.test', '--out', 'ochna.d.ts'], h.io);
    expect(readFileSync(join(dir, 'ochna.d.ts'), 'utf8')).toContain('export declare const OchnaSchemaVersion: 5;');
  });

  it('--from-file works offline', async () => {
    writeFileSync(join(dir, 'schema.json'), JSON.stringify(schemaV(9)));
    const h = harness({
      fetch: () => {
        throw new Error('must not fetch');
      }
    });
    expect(await run(['codegen', '--from-file', 'schema.json', '--out', 'o.ts'], h.io)).toBe(0);
    expect(readFileSync(join(dir, 'o.ts'), 'utf8')).toBe(generateTypes(schemaV(9)));
  });

  it('does not rewrite an unchanged file', async () => {
    writeFileSync(join(dir, 'schema.json'), JSON.stringify(schemaV(2)));
    const h = harness();
    await run(['codegen', '--from-file', 'schema.json', '--out', 'o.ts'], h.io);
    const past = new Date(Date.now() - 60_000);
    utimesSync(join(dir, 'o.ts'), past, past);
    const h2 = harness();
    await run(['codegen', '--from-file', 'schema.json', '--out', 'o.ts'], h2.io);
    expect(Math.abs(statSync(join(dir, 'o.ts')).mtimeMs - past.getTime())).toBeLessThan(1000);
    expect(h2.out.join('')).toContain('unchanged o.ts');
  });

  it('reports server errors with a non-zero exit code and writes nothing', async () => {
    const mock = mockFetch(() => ({ status: 401, body: { error: { code: 'unauthorized', message: 'no token' } } }));
    const h = harness({ fetch: mock.fetch });
    expect(await run(['codegen', '--url', 'http://x.test'], h.io)).toBe(1);
    expect(h.err.join('')).toContain('401 unauthorized: no token');
    expect(existsSync(join(dir, 'ochna.generated.ts'))).toBe(false);
  });

  it('reports network errors', async () => {
    const mock = mockFetch(() => ({ networkError: new TypeError('connect ECONNREFUSED') }));
    const h = harness({ fetch: mock.fetch });
    expect(await run(['codegen', '--url', 'http://x.test'], h.io)).toBe(1);
    expect(h.err.join('')).toContain('ECONNREFUSED');
  });

  it('reports a bad schema file', async () => {
    writeFileSync(join(dir, 'bad.json'), '{nope');
    writeFileSync(join(dir, 'wrong.json'), '{"version":1}');
    const h = harness();
    expect(await run(['codegen', '--from-file', 'bad.json'], h.io)).toBe(1);
    expect(h.err.join('')).toContain('not valid JSON');
    const h2 = harness();
    expect(await run(['codegen', '--from-file', 'wrong.json'], h2.io)).toBe(1);
    expect(h2.err.join('')).toContain('collections');
    const h3 = harness();
    expect(await run(['codegen', '--from-file', 'missing.json'], h3.io)).toBe(1);
    expect(h3.err.join('')).toContain('cannot read');
  });

  it('usage errors exit with 2', async () => {
    for (const argv of [
      ['codegen'],
      ['nope'],
      ['codegen', '--bogus'],
      ['codegen', '--from-file', 'x', '--watch'],
      ['codegen', '--url', 'x', '--interval', '0'],
      ['codegen', '--url', 'x', 'extra'],
      []
    ]) {
      const h = harness();
      expect(await run(argv, h.io), argv.join(' ')).toBe(2);
    }
  });

  it('--help and --version exit with 0', async () => {
    const h = harness();
    expect(await run(['--help'], h.io)).toBe(0);
    expect(h.out.join('')).toContain('ochna codegen');
    const h2 = harness();
    expect(await run(['--version'], h2.io)).toBe(0);
    expect(h2.out.join('')).toBe(`${VERSION}\n`);
  });

  it('VERSION matches package.json', () => {
    expect(VERSION).toBe(pkg.version);
  });
});

describe('ochna codegen --watch', () => {
  it('polls the version and rewrites only when it changed', async () => {
    let version = 1;
    let extra: string[] = [];
    let failNext = false;
    const mock = mockFetch(() => {
      if (failNext) {
        failNext = false;
        return { networkError: new TypeError('blip') };
      }
      return { body: schemaV(version, extra) };
    });
    const ac = new AbortController();
    const h = harness({ fetch: mock.fetch, signal: ac.signal });
    const done = run(['codegen', '--url', 'http://x.test', '--out', 'o.ts', '--watch', '--interval', '0.01'], h.io);
    const file = join(dir, 'o.ts');

    await vi.waitFor(() => {
      expect(mock.calls.length).toBeGreaterThan(3); // it keeps polling...
    });
    expect(readFileSync(file, 'utf8')).toBe(generateTypes(schemaV(1)));
    expect(h.out.filter((l) => l.startsWith('wrote'))).toHaveLength(1); // ...but wrote once

    // same version, different content: not rewritten (the version is the change signal)
    extra = ['body'];
    await tick(40);
    expect(readFileSync(file, 'utf8')).toBe(generateTypes(schemaV(1)));

    // a transient error is reported once and polling continues
    failNext = true;
    await vi.waitFor(() => {
      expect(h.err.join('')).toContain('blip');
    });

    version = 2;
    await vi.waitFor(() => {
      expect(readFileSync(file, 'utf8')).toBe(generateTypes(schemaV(2, ['body'])));
    });
    expect(h.out.filter((l) => l.startsWith('wrote'))).toHaveLength(2);

    // a version that moves backwards (dev database reset) is also picked up
    version = 0;
    extra = [];
    await vi.waitFor(() => {
      expect(readFileSync(file, 'utf8')).toBe(generateTypes(schemaV(0)));
    });

    ac.abort();
    expect(await done).toBe(0);
  });

  it('fails fast if the first fetch fails', async () => {
    const mock = mockFetch(() => ({ status: 500, body: { error: { code: 'internal_error', message: 'x' } } }));
    const h = harness({ fetch: mock.fetch, signal: new AbortController().signal });
    expect(await run(['codegen', '--url', 'http://x.test', '--watch'], h.io)).toBe(1);
  });
});
