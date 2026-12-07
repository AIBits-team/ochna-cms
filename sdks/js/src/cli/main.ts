import { mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { createClient } from '../client.js';
import { generateTypes, parseSchema } from '../codegen/generate.js';
import { NetworkError, OchnaError } from '../errors.js';
import type { FetchLike } from '../http.js';
import type { SchemaSnapshot } from '../schema.js';
import { VERSION } from '../version.js';

export interface CliIO {
  stdout: (text: string) => void;
  stderr: (text: string) => void;
  env: Record<string, string | undefined>;
  cwd: string;
  /** `fetch` used to reach the server (tests inject a mock). */
  fetch?: FetchLike;
  /** Stops `--watch` (the entry point wires SIGINT and SIGTERM to it). */
  signal?: AbortSignal;
}

const USAGE = `ochna ${VERSION}

Usage:
  ochna codegen [options]

Generate TypeScript types from the Ochna schema (GET /schema).

Options:
  --url <url>          Server URL (env OCHNA_URL), e.g. http://localhost:8080
  --token <token>      API token sent as a Bearer token (env OCHNA_TOKEN)
  --from-file <file>   Read the schema from a JSON file instead of a server
  --out <file>         Output file. Default: ochna.generated.ts. A name ending in
                       .d.ts produces declarations (export declare const ...)
  --watch              Poll the schema version and rewrite the file when it changes
  --interval <sec>     Polling interval for --watch, in seconds. Default: 2
  -h, --help           Show this help
  -v, --version        Show the version
`;

class UsageError extends Error {}

const DEFAULT_OUT = 'ochna.generated.ts';
const DEFAULT_INTERVAL_SEC = 2;

/** Run the CLI. Resolves with the process exit code (0 ok, 1 failure, 2 bad usage). */
export async function run(argv: readonly string[], partialIo: Partial<CliIO> = {}): Promise<number> {
  const io: CliIO = {
    stdout: (t) => process.stdout.write(t),
    stderr: (t) => process.stderr.write(t),
    env: process.env,
    cwd: process.cwd(),
    ...partialIo
  };
  try {
    return await runInner(argv, io);
  } catch (error) {
    if (error instanceof UsageError) {
      io.stderr(`error: ${error.message}\n\n${USAGE}`);
      return 2;
    }
    if (isAbort(error, io.signal)) return 0;
    io.stderr(`error: ${describeError(error)}\n`);
    return 1;
  }
}

async function runInner(argv: readonly string[], io: CliIO): Promise<number> {
  let parsed;
  try {
    parsed = parseArgs({
      args: [...argv],
      allowPositionals: true,
      options: {
        url: { type: 'string' },
        token: { type: 'string' },
        out: { type: 'string', short: 'o' },
        'from-file': { type: 'string' },
        watch: { type: 'boolean', short: 'w' },
        interval: { type: 'string' },
        help: { type: 'boolean', short: 'h' },
        version: { type: 'boolean', short: 'v' }
      }
    });
  } catch (error) {
    throw new UsageError(error instanceof Error ? error.message : String(error));
  }
  const { values, positionals } = parsed;

  if (values.version) {
    io.stdout(`${VERSION}\n`);
    return 0;
  }
  if (values.help || positionals.length === 0) {
    io.stdout(USAGE);
    return positionals.length === 0 && !values.help ? 2 : 0;
  }
  const [command, ...rest] = positionals;
  if (command !== 'codegen') throw new UsageError(`unknown command "${command ?? ''}"`);
  if (rest.length > 0) throw new UsageError(`unexpected argument "${rest[0] ?? ''}"`);

  const fromFile = values['from-file'];
  const url = values.url ?? io.env.OCHNA_URL;
  const token = values.token ?? io.env.OCHNA_TOKEN;
  const watch = values.watch ?? false;
  const intervalSec = parseInterval(values.interval);

  if (fromFile !== undefined && watch) throw new UsageError('--watch cannot be combined with --from-file');
  if (fromFile === undefined && !url) {
    throw new UsageError('--url (or OCHNA_URL) or --from-file is required');
  }

  const out = resolve(io.cwd, values.out ?? DEFAULT_OUT);
  const declaration = out.endsWith('.d.ts');
  const log = (message: string) => {
    io.stdout(`${message}\n`);
  };

  const emit = async (schema: SchemaSnapshot): Promise<void> => {
    const code = generateTypes(schema, { declaration });
    const written = await writeIfChanged(out, code);
    const n = schema.collections.length;
    log(
      `${written ? 'wrote' : 'unchanged'} ${values.out ?? DEFAULT_OUT} ` +
        `(schema version ${schema.version}, ${n} collection${n === 1 ? '' : 's'})`
    );
  };

  if (fromFile !== undefined) {
    await emit(await readSchemaFile(resolve(io.cwd, fromFile)));
    return 0;
  }

  const client = createClient({
    url: url ?? '',
    ...(token ? { token } : {}),
    ...(io.fetch ? { fetch: io.fetch } : {})
  });
  const signal = io.signal;
  const fetchSchema = () => client.schema.get(signal ? { signal } : {});

  const first = parseSchema(await fetchSchema());
  await emit(first);
  if (!watch) return 0;

  log(`watching ${url ?? ''} every ${intervalSec}s (Ctrl+C to stop)`);
  let lastVersion = first.version;
  let lastError = '';
  while (!signal?.aborted) {
    await sleep(intervalSec * 1000, signal);
    if (signal?.aborted) break;
    try {
      const schema = parseSchema(await fetchSchema());
      lastError = '';
      // `!==`, not `>`: a dev database reset moves the version backwards.
      if (schema.version !== lastVersion) {
        await emit(schema);
        lastVersion = schema.version;
      }
    } catch (error) {
      if (isAbort(error, signal)) break;
      const message = describeError(error);
      if (message !== lastError) io.stderr(`warning: ${message} (will keep trying)\n`);
      lastError = message;
    }
  }
  return 0;
}

function parseInterval(raw: string | undefined): number {
  if (raw === undefined) return DEFAULT_INTERVAL_SEC;
  const n = Number(raw);
  if (!Number.isFinite(n) || n <= 0) throw new UsageError('--interval must be a positive number of seconds');
  return n;
}

async function readSchemaFile(path: string): Promise<SchemaSnapshot> {
  let text: string;
  try {
    text = await readFile(path, 'utf8');
  } catch (error) {
    throw new Error(`cannot read ${path}: ${describeError(error)}`, { cause: error });
  }
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch (error) {
    throw new Error(`${path} is not valid JSON: ${describeError(error)}`, { cause: error });
  }
  return parseSchema(json);
}

/** Write via a temp file and rename so editors and watchers never see a half-written file. */
async function writeIfChanged(path: string, content: string): Promise<boolean> {
  try {
    if ((await readFile(path, 'utf8')) === content) return false;
  } catch {
    // does not exist yet
  }
  await mkdir(dirname(path), { recursive: true });
  const tmp = `${path}.${process.pid}.tmp`;
  await writeFile(tmp, content, 'utf8');
  await rename(tmp, path);
  return true;
}

function sleep(ms: number, signal: AbortSignal | undefined): Promise<void> {
  return new Promise((resolveSleep) => {
    if (signal?.aborted) { resolveSleep(); return; }
    const done = () => {
      clearTimeout(timer);
      signal?.removeEventListener('abort', done);
      resolveSleep();
    };
    const timer = setTimeout(done, ms);
    signal?.addEventListener('abort', done, { once: true });
  });
}

function isAbort(error: unknown, signal: AbortSignal | undefined): boolean {
  return signal?.aborted === true && !(error instanceof OchnaError);
}

function describeError(error: unknown): string {
  if (error instanceof OchnaError) {
    return error.status > 0
      ? `server answered ${error.status} ${error.code}: ${error.message}`
      : `${error.code}: ${error.message}`;
  }
  if (error instanceof NetworkError) {
    const cause = error.cause instanceof Error ? ` (${error.cause.message})` : '';
    return `${error.message}${cause}`;
  }
  return error instanceof Error ? error.message : String(error);
}
