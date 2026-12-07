// Runs the integration tests (test/integration) against a real ochna-server:
//   1. starts a throw-away PostgreSQL via crates/scripts/test-pg.sh (unless OCHNA_E2E_DATABASE_URL is given),
//   2. creates a fresh database,
//   3. builds (unless OCHNA_E2E_SERVER_BIN is set) and starts two server nodes on that database:
//      the main one, and one whose access tokens live 1 s and refresh tokens 6 s (for token_expired),
//   4. runs `vitest run -c vitest.integration.config.ts` with OCHNA_E2E_* set,
//   5. stops everything it started.
//
// Environment (all optional): PGPORT (default 5433), PGDATA_DIR, PGSOCKDIR, PGBIN (see test-pg.sh),
// CARGO_TARGET_DIR, OCHNA_E2E_SERVER_BIN, OCHNA_E2E_DATABASE_URL (admin URL of an existing server,
// then PostgreSQL is neither started nor stopped). Extra arguments are passed to vitest.
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const jsRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = resolve(jsRoot, '..', '..');
const testPg = join(repoRoot, 'crates', 'scripts', 'test-pg.sh');
const env = process.env;

const ADMIN_EMAIL = 'admin@example.com';
const ADMIN_PASSWORD = 'correct horse battery staple';
const JWT_SECRET = randomBytes(24).toString('hex');

const children = [];
let startedPg = false;
let dbName;
let adminUrl;
let pgEnv;

function log(message) {
  console.log(`[e2e] ${message}`);
}

function sh(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, { encoding: 'utf8', ...options });
  if (res.status !== 0) {
    throw new Error(`${cmd} ${args.join(' ')} failed (${res.status}): ${res.stderr || res.stdout}`);
  }
  return res.stdout;
}

function psql(sql, db = 'postgres') {
  const bin = join(env.PGBIN ?? '/usr/lib/postgresql/16/bin', 'psql');
  const u = new URL(adminUrl);
  return sh(bin, ['-h', u.hostname, '-p', u.port || '5432', '-U', u.username || 'postgres', '-d', db, '-Atc', sql]);
}

function freePort() {
  return new Promise((res, rej) => {
    const srv = createServer();
    srv.once('error', rej);
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      srv.close(() => {
        res(port);
      });
    });
  });
}

async function waitHealthy(base, child, name) {
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) throw new Error(`${name} exited early (code ${child.exitCode})`);
    try {
      if ((await fetch(`${base}/health`)).ok) return;
    } catch {
      // not listening yet
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`${name} did not become healthy`);
}

function startServer(bin, name, port, extraEnv) {
  const child = spawn(bin, [], {
    env: {
      ...env,
      DATABASE_URL: `${adminUrl.replace(/\/[^/]*$/, '')}/${dbName}`,
      OCHNA_BIND: `127.0.0.1:${port}`,
      OCHNA_NODE_ID: name,
      OCHNA_JWT_SECRET: JWT_SECRET,
      OCHNA_ADMIN_EMAIL: ADMIN_EMAIL,
      OCHNA_ADMIN_PASSWORD: ADMIN_PASSWORD,
      RUST_LOG: env.RUST_LOG ?? 'warn',
      ...extraEnv
    },
    stdio: ['ignore', 'inherit', 'inherit']
  });
  children.push(child);
  return child;
}

async function cleanup() {
  for (const child of children) {
    if (child.exitCode === null) child.kill('SIGTERM');
  }
  await Promise.all(
    children.map(
      (child) =>
        new Promise((r) => {
          if (child.exitCode !== null) r();
          else child.once('exit', () => r());
          setTimeout(r, 5000);
        })
    )
  );
  if (dbName && adminUrl) {
    try {
      psql(`DROP DATABASE IF EXISTS "${dbName}" WITH (FORCE)`);
    } catch (e) {
      log(`could not drop ${dbName}: ${e.message}`);
    }
  }
  if (startedPg) spawnSync(testPg, ['stop'], { env: pgEnv, stdio: 'inherit' });
}

async function main() {
  if (env.OCHNA_E2E_DATABASE_URL) {
    adminUrl = env.OCHNA_E2E_DATABASE_URL;
  } else {
    pgEnv = { ...env, PGPORT: env.PGPORT ?? '5433' };
    const running = spawnSync(testPg, ['status'], { env: pgEnv, stdio: 'ignore' }).status === 0;
    sh(testPg, ['start'], { env: pgEnv });
    startedPg = !running;
    adminUrl = `postgres://postgres@127.0.0.1:${pgEnv.PGPORT}/postgres`;
    log(`PostgreSQL on port ${pgEnv.PGPORT} (${startedPg ? 'started by this run' : 'already running'})`);
  }
  dbName = `ochna_sdk_e2e_${randomBytes(4).toString('hex')}`;
  psql(`CREATE DATABASE "${dbName}"`);
  log(`database ${dbName}`);

  let bin = env.OCHNA_E2E_SERVER_BIN;
  if (!bin) {
    log('building ochna-server (set OCHNA_E2E_SERVER_BIN to skip)');
    const build = spawnSync('cargo', ['build', '-p', 'ochna-server', '--bin', 'ochna-server'], {
      cwd: repoRoot,
      stdio: 'inherit'
    });
    if (build.status !== 0) throw new Error('cargo build failed');
    bin = join(env.CARGO_TARGET_DIR ?? join(repoRoot, 'target'), 'debug', 'ochna-server');
  }

  const [mainPort, shortPort] = [await freePort(), await freePort()];
  const main = startServer(bin, 'e2e-main', mainPort, {});
  const mainUrl = `http://127.0.0.1:${mainPort}`;
  await waitHealthy(mainUrl, main, 'main node');
  const short = startServer(bin, 'e2e-short', shortPort, {
    OCHNA_ACCESS_TOKEN_TTL_SECS: '1',
    OCHNA_REFRESH_TOKEN_TTL_SECS: '6'
  });
  const shortUrl = `http://127.0.0.1:${shortPort}`;
  await waitHealthy(shortUrl, short, 'short-lived-token node');
  log(`servers: ${mainUrl} and ${shortUrl}`);

  const vitest = join(jsRoot, 'node_modules', 'vitest', 'vitest.mjs');
  const run = spawn(process.execPath, [vitest, 'run', '-c', 'vitest.integration.config.ts', ...process.argv.slice(2)], {
    cwd: jsRoot,
    stdio: 'inherit',
    env: {
      ...env,
      OCHNA_E2E_URL: mainUrl,
      OCHNA_E2E_SHORT_URL: shortUrl,
      OCHNA_E2E_ADMIN_EMAIL: ADMIN_EMAIL,
      OCHNA_E2E_ADMIN_PASSWORD: ADMIN_PASSWORD
    }
  });
  return new Promise((res) => run.on('exit', (code) => res(code ?? 1)));
}

let code = 1;
try {
  code = await main();
} catch (error) {
  console.error(`[e2e] ${error instanceof Error ? error.message : String(error)}`);
} finally {
  await cleanup();
}
process.exit(code);
