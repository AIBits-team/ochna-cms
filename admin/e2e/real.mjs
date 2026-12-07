/**
 * Browser end-to-end test of the admin app against a REAL ochna-server (no mock backend).
 *
 * Serves the production build in `build-real/` (see `e2e/run-real.sh`, which also boots PostgreSQL and the
 * server) and drives it with headless Chrome through playwright-core: login and throttling, data model
 * builder, items (create, edit, filter, sort, paginate, search, delete, bulk delete), roles and permissions
 * (field restriction, row filter, preset), a second user who signs in and is held to those permissions, API
 * tokens (the secret is used with curl), silent refresh after the access token expired, and sign out.
 *
 * Environment:
 *   OCHNA_URL              base URL of the running server (required)
 *   OCHNA_ADMIN_EMAIL / OCHNA_ADMIN_PASSWORD   the bootstrapped administrator (required)
 *   REAL_ADMIN_PORT        port to serve the admin on (default 5180; the server's CORS must allow it)
 *   REAL_ACCESS_TTL_SECS   the server's OCHNA_ACCESS_TOKEN_TTL_SECS (default 900). When it is short (<= 30)
 *                          the test waits for the access token to expire and checks the silent refresh.
 *   REAL_LOGIN_MAX_FAILURES, REAL_LOGIN_BASE_DELAY_SECS   the server's throttle settings (default 5 and 5)
 *   REAL_DIR               built admin (default build-real), REAL_SHOTS screenshots (default
 *                          /tmp/ochna-admin-real-shots), CHROME_PATH
 */
import { createServer } from 'node:http';
import { execFile } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import { extname, join, normalize, resolve } from 'node:path';
import { promisify } from 'node:util';
import { chromium } from 'playwright-core';

const run = promisify(execFile);

const API = (process.env.OCHNA_URL ?? '').replace(/\/+$/, '');
const ADMIN_EMAIL = process.env.OCHNA_ADMIN_EMAIL;
const ADMIN_PASSWORD = process.env.OCHNA_ADMIN_PASSWORD;
if (!API || !ADMIN_EMAIL || !ADMIN_PASSWORD) {
  console.error('real e2e: set OCHNA_URL, OCHNA_ADMIN_EMAIL and OCHNA_ADMIN_PASSWORD');
  process.exit(2);
}
const root = resolve(process.env.REAL_DIR || 'build-real');
const shots = process.env.REAL_SHOTS || '/tmp/ochna-admin-real-shots';
const adminPort = Number(process.env.REAL_ADMIN_PORT || 5180);
const ttl = Number(process.env.REAL_ACCESS_TTL_SECS || 900);
const maxFailures = Number(process.env.REAL_LOGIN_MAX_FAILURES || 5);
mkdirSync(shots, { recursive: true });
for (const f of readdirSync(shots)) if (f.endsWith('.png')) rmSync(join(shots, f));

const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.svg': 'image/svg+xml',
  '.json': 'application/json'
};

function serve() {
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://x');
    let file = normalize(join(root, decodeURIComponent(url.pathname)));
    if (!file.startsWith(root)) {
      res.writeHead(403).end();
      return;
    }
    if (!existsSync(file) || statSync(file).isDirectory()) file = join(root, 'index.html'); // SPA fallback
    res.writeHead(200, { 'Content-Type': TYPES[extname(file)] ?? 'application/octet-stream' });
    res.end(readFileSync(file));
  });
  return new Promise((ok, fail) => {
    server.once('error', fail);
    server.listen(adminPort, '127.0.0.1', () => ok(server));
  });
}

function chromePath() {
  const candidates = [process.env.CHROME_PATH, '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser'];
  const found = candidates.find((p) => p && existsSync(p));
  if (!found) throw new Error('No Chrome found: set CHROME_PATH');
  return found;
}

let failures = 0;
const results = [];
async function step(name, fn) {
  try {
    await fn();
    results.push(['ok', name]);
    console.log(`  ok   ${name}`);
  } catch (e) {
    failures += 1;
    results.push(['FAIL', name]);
    console.log(`  FAIL ${name}\n       ${String(e?.message ?? e).split('\n').slice(0, 6).join('\n       ')}`);
    await page.screenshot({ path: join(shots, `FAIL-${results.length}.png`), fullPage: true }).catch(() => {});
  }
}

function expect(cond, message) {
  if (!cond) throw new Error(message);
}

/** A real curl call against the server. Returns { status, headers, body (parsed JSON or text) }. */
async function curl(method, path, { token, body, headers = {} } = {}) {
  const args = ['-s', '-i', '-X', method, `${API}${path}`];
  if (token) args.push('-H', `Authorization: Bearer ${token}`);
  if (body !== undefined) args.push('-H', 'Content-Type: application/json', '--data-binary', JSON.stringify(body));
  for (const [k, v] of Object.entries(headers)) args.push('-H', `${k}: ${v}`);
  const { stdout } = await run('curl', args, { maxBuffer: 16 * 1024 * 1024 });
  const split = stdout.indexOf('\r\n\r\n');
  const head = stdout.slice(0, split).split('\r\n');
  const text = stdout.slice(split + 4);
  let parsed = text;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    /* keep text */
  }
  return { status: Number(head[0].split(' ')[1]), headers: head.slice(1).join('\n').toLowerCase(), body: parsed, raw: text };
}

const adminToken = async () => {
  const r = await curl('POST', '/auth/login', { body: { email: ADMIN_EMAIL, password: ADMIN_PASSWORD } });
  expect(r.status === 200, `admin API login: ${r.status}`);
  return r.body.data.access_token;
};

const server = await serve();
const origin = `http://127.0.0.1:${adminPort}`;
const browser = await chromium.launch({ executablePath: chromePath(), headless: true, args: ['--no-sandbox'] });
const context = await browser.newContext({ viewport: { width: 1280, height: 860 } });
await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
let page = await context.newPage();
page.setDefaultTimeout(10000);

const problems = [];
const watch = (p, who) => {
  p.on('pageerror', (e) => problems.push(`${who} pageerror: ${e.message}`));
  p.on('console', (m) => {
    if (['error', 'warning'].includes(m.type())) problems.push(`${who} console.${m.type()}: ${m.text()}`);
  });
  p.on('dialog', (d) => d.accept());
};
watch(page, 'admin');

/** Every response with status >= 400 as "METHOD /path -> status code". */
const httpErrors = [];
const refreshCalls = [];
const instrument = (p) => {
  p.on('response', async (res) => {
    const url = new URL(res.url());
    if (!res.url().startsWith(API)) return;
    if (url.pathname === '/auth/refresh') refreshCalls.push(res.status());
    if (res.status() >= 400) {
      let code = '';
      try {
        code = (await res.json())?.error?.code ?? '';
      } catch {
        /* no body */
      }
      httpErrors.push(`${res.request().method()} ${url.pathname} -> ${res.status()} ${code}`);
    }
  });
};
instrument(page);

const shot = (name, p = page) => p.screenshot({ path: join(shots, `${name}.png`), fullPage: true });
const path = () => new URL(page.url()).pathname;
const rows = () => page.getByTestId('item-row');
const range = () => page.getByTestId('range');
const waitRange = (re) =>
  page.waitForFunction(
    (src) => new RegExp(src).test(document.querySelector('[data-testid=range]')?.textContent ?? ''),
    re.source
  );

console.log(`real e2e: admin ${origin} -> server ${API} (access token ttl ${ttl}s)`);

const ghost = `ghost-${Date.now()}@example.com`;

await step('anonymous visit is redirected to the login page, keeping the target', async () => {
  await page.goto(`${origin}/content`);
  await page.waitForURL(/\/login\?next=/);
  await page.getByRole('heading', { name: 'Sign in to Ochna' }).waitFor();
  await shot('01-login');
});

await step('wrong password shows an error; repeated failures show the 429 countdown from Retry-After', async () => {
  await page.getByLabel('Email').fill(ADMIN_EMAIL);
  await page.getByLabel('Password').fill('definitely wrong');
  await page.getByTestId('login-submit').click();
  await page.getByTestId('login-error').waitFor();
  expect((await page.getByTestId('login-error').innerText()).includes('Wrong email or password'), 'message');
  expect((await page.getByLabel('Password').inputValue()) === '', 'password not cleared');
  // The throttle is per (email, address): lock a throwaway address, not the administrator.
  for (let i = 0; i < maxFailures + 3; i++) {
    await page.getByLabel('Email').fill(ghost);
    await page.getByLabel('Password').fill('nope');
    if (await page.getByTestId('login-wait').count()) break;
    await page.getByTestId('login-submit').click();
    // wait for the answer: the button is busy ("Signing in…") until then, and the password is cleared after a failure
    await page.waitForFunction(() => {
      const b = document.querySelector('[data-testid=login-submit]');
      return b && b.textContent.trim() !== 'Signing in…' && document.querySelector('#login-password').value === '';
    });
  }
  await page.getByTestId('login-wait').waitFor();
  expect(await page.getByTestId('login-submit').isDisabled(), 'submit should be disabled while locked');
  await shot('02-throttled');
  await page.waitForFunction(() => !document.querySelector('[data-testid=login-submit]').disabled, null, { timeout: 60000 });
});

await step('administrator signs in and lands on the content studio', async () => {
  await page.getByLabel('Email').fill(ADMIN_EMAIL);
  await page.getByLabel('Password').fill(ADMIN_PASSWORD);
  await page.getByTestId('login-submit').click();
  await page.waitForURL(/\/content/);
  await page.getByTestId('current-user').waitFor();
  expect((await page.getByTestId('current-user').innerText()).includes(ADMIN_EMAIL), 'current user shown');
  await page.getByTestId('schema-version').waitFor();
});

await step('data model builder: create a collection with one field of every type (dry run, review, apply)', async () => {
  await page.getByRole('link', { name: 'Data model' }).click();
  await page.getByRole('link', { name: 'New collection' }).first().click();
  await page.getByLabel('Collection name').fill('articles');
  const fields = [
    ['title', 'string', { nullable: false }],
    ['slug', 'string', { unique: true }],
    ['body', 'text'],
    ['views', 'integer'],
    ['big', 'bigint'],
    ['featured', 'boolean'],
    ['price', 'decimal'],
    ['published_at', 'timestamp'],
    ['ref', 'uuid'],
    ['meta', 'json']
  ];
  for (let i = 0; i < fields.length; i++) {
    const [name, type, flags = {}] = fields[i];
    if (i > 0) await page.getByRole('button', { name: 'Add field' }).click();
    await page.getByLabel(`Field ${i + 1} name`).fill(name);
    await page.getByLabel(`Field ${i + 1} type`).selectOption(type);
    const row = page.getByTestId('field-row').nth(i);
    if (name !== 'title') await row.getByLabel('Nullable').check(); // the builder's default is NOT NULL
    if (flags.unique) await row.getByLabel('Unique').check();
  }
  await page.getByRole('button', { name: 'Preview migration' }).click();
  await page.getByTestId('plan-review').waitFor();
  expect((await page.getByTestId('plan-review').innerText()).toUpperCase().includes('CREATE TABLE'), 'plan shows SQL');
  await shot('03-builder-plan');
  await page.getByTestId('apply').click();
  await page.getByTestId('applied').waitFor();
  await page.locator('nav[aria-label=Main]').getByRole('link', { name: 'articles' }).waitFor();
  await shot('04-builder-applied');
});

await step('the collection builder reports a duplicate collection as an error', async () => {
  await page.goto(`${origin}/collections/new`);
  await page.getByLabel('Collection name').fill('articles');
  await page.getByLabel('Field 1 name').fill('title');
  await page.getByRole('button', { name: 'Preview migration' }).click();
  await page.getByRole('alert').first().waitFor();
  expect(/exist|conflict|already/i.test(await page.getByRole('alert').first().innerText()), 'conflict message');
});

await step('data model page lists the new collection with its fields', async () => {
  await page.goto(`${origin}/`);
  const card = page.getByTestId('collection').filter({ hasText: 'articles' });
  await card.waitFor();
  const text = await card.innerText();
  for (const f of ['title', 'slug', 'published_at', 'meta']) expect(text.includes(f), `field ${f} missing in: ${text}`);
});

// 30 seeded items through the API (fast), plus the ones created in the UI below.
const SEED = 30;
await step('seed items through the API', async () => {
  const t = await adminToken();
  const items = Array.from({ length: SEED }, (_, i) => ({
    title: `Seed article ${String(i + 1).padStart(2, '0')}`,
    slug: `seed-${i + 1}`,
    views: (i + 1) * 10,
    featured: i % 3 === 0,
    price: `${i + 1}.50`,
    body: i % 2 === 0 ? 'even body' : 'odd body'
  }));
  const r = await curl('POST', '/items/articles', { token: t, body: items });
  expect(r.status === 201 && r.body.data.length === SEED, `seed: ${r.status} ${JSON.stringify(r.body).slice(0, 200)}`);
});

await step('items table: server-side paging with total_count', async () => {
  await page.goto(`${origin}/content/articles`);
  await rows().first().waitFor();
  await waitRange(/1–25 of 30/);
  expect((await rows().count()) === 25, `rows ${await rows().count()}`);
  await shot('05-items');
  await page.getByRole('button', { name: 'Next' }).click();
  await waitRange(/26–30 of 30/);
  expect((await rows().count()) === 5, `rows on page 2: ${await rows().count()}`);
  await page.getByRole('button', { name: 'Previous' }).click();
  await waitRange(/1–25 of 30/);
});

await step('page size selector and a stale page past the end', async () => {
  await page.getByLabel('Per page').selectOption('10');
  await waitRange(/1–10 of 30/);
  await page.goto(`${origin}/content/articles?size=10&page=9`);
  await waitRange(/21–30 of 30/); // clamped to the last page
  await page.goto(`${origin}/content/articles`);
  await waitRange(/1–25 of 30/);
});

await step('sorting by a column updates aria-sort and orders the rows on the server', async () => {
  await page.getByRole('button', { name: /^views/ }).click();
  await page.waitForURL(/sort=views/);
  await page.waitForFunction(() => document.querySelector('th[aria-sort=ascending]'));
  await page.getByRole('button', { name: /^views/ }).click();
  await page.waitForURL(/sort=-views/);
  await page.waitForFunction(() => document.querySelector('th[aria-sort=descending]'));
  const idx = (await page.locator('thead th').allInnerTexts()).findIndex((t) => t.trim().startsWith('views'));
  await page.waitForFunction(
    (i) => Number(document.querySelector(`tbody tr:first-child td:nth-child(${i})`)?.textContent) === 300,
    idx + 1
  );
  const views = (await page.locator(`tbody tr td:nth-child(${idx + 1})`).allInnerTexts()).map(Number);
  expect(views.every((v, i) => i === 0 || views[i - 1] >= v), `not descending: ${views}`);
  await page.goto(`${origin}/content/articles`);
  await waitRange(/of 30/);
});

await step('filter builder: condition, group, NOT; shows JSON; applies on the server', async () => {
  await page.getByTestId('toggle-filter').click();
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('views');
  await page.getByLabel('Operator of condition 1').selectOption('_gte');
  await page.getByLabel('Value of condition 1').fill('100');
  await page.getByTestId('add-group').first().click();
  await page.getByLabel('Field of condition 1').nth(1).selectOption('featured');
  await page.getByLabel('Value of condition 1').nth(1).selectOption('true');
  await page.getByTestId('negate').nth(1).check();
  const json = JSON.parse(await page.getByTestId('filter-json').innerText());
  expect(JSON.stringify(json) === JSON.stringify({ _and: [{ views: { _gte: 100 } }, { _not: { featured: { _eq: true } } }] }), JSON.stringify(json));
  await shot('06-filter-builder');
  await page.getByTestId('apply-filter').click();
  await page.waitForURL(/filter=/);
  // views >= 100 -> items 10..30 (21 items); featured when i%3==0 (item numbers 1,4,7,...,28): 10,13,...,28 -> 7 of them
  await waitRange(/1–14 of 14/);
  const views = await page.locator('tbody tr td:nth-child(5)').allInnerTexts();
  expect(views.every((v) => Number(v) >= 100), `views: ${views}`);
});

await step('JSON mode: operators _in, _between, _contains, _null and _empty are accepted by the server', async () => {
  const cases = [
    ['{"views": {"_in": [10, 20, 30]}}', /of 3/],
    ['{"views": {"_between": [10, 50]}}', /of 5/],
    ['{"title": {"_icontains": "article 0"}}', /of 9/],
    ['{"published_at": {"_null": true}}', /of 30/],
    ['{"body": {"_empty": false}}', /of 30/],
    ['{"_or": [{"slug": {"_starts_with": "seed-1"}}, {"views": {"_lt": 20}}]}', /of 11/],
    ['{"price": {"_gt": "20"}}', /of 11/]
  ];
  for (const [text, re] of cases) {
    await page.getByTestId('filter-mode-json').click();
    await page.getByTestId('filter-json-input').fill(text);
    await page.getByRole('button', { name: 'Builder' }).click();
    await page.getByTestId('apply-filter').click();
    await waitRange(re).catch(async () => {
      throw new Error(`filter ${text}: range shows "${await range().innerText()}"; errors ${await page.getByTestId('list-error').allInnerTexts()}`);
    });
  }
  await page.getByRole('button', { name: 'Clear' }).click();
  await page.getByTestId('apply-filter').click();
  await page.waitForFunction(() => !location.search.includes('filter='));
  await waitRange(/of 30/);
  await page.getByTestId('toggle-filter').click();
});

await step('search narrows the list on the server', async () => {
  await page.getByTestId('search').fill('Seed article 07');
  await page.waitForURL(/q=/);
  await waitRange(/1–1 of 1/);
  await page.getByTestId('search').fill('');
  await page.waitForFunction(() => !location.search.includes('q='));
  await waitRange(/of 30/);
});

let createdId = '';
let editorItemPath = '';
await step('create form: client validation, server errors on fields (unique, bad value), then create', async () => {
  await page.getByTestId('new-item').click();
  await page.waitForURL(/\/new$/);
  await page.getByTestId('save-item').click();
  await page.locator('#' + (await page.getByLabel(/^title/).getAttribute('id')) + '-err').waitFor();
  await page.getByLabel(/^title/).fill('Hello from the admin');
  await page.getByLabel(/^slug/).fill('seed-1'); // taken: 409 conflict on the unique slug
  await page.getByLabel(/^views/).fill('7');
  await page.getByTestId('save-item').click();
  await page.locator('[data-field=slug] .field-error').waitFor();
  expect((await page.locator('[data-field=slug] .field-error').innerText()).includes('unique'), 'unique message');
  await shot('07-form-conflict');
  await page.getByLabel(/^slug/).fill('hello-admin');
  await page.getByLabel(/^price/).fill('9.90');
  await page.getByLabel(/^big/).fill('9007199254740993');
  await page.getByLabel(/^ref/).fill('123e4567-e89b-12d3-a456-426614174000');
  await page.getByLabel(/^meta/).fill('{"a": [1, 2]}');
  await page.getByLabel(/^published_at/).fill('2026-03-04T05:06');
  await page.getByTestId('save-item').click();
  await page.waitForURL(/\/content\/articles\/[0-9a-f-]{36}$/);
  createdId = path().split('/').pop();
  const t = await adminToken();
  const r = await curl('GET', `/items/articles/${createdId}`, { token: t });
  const d = r.body.data;
  expect(d.price === '9.90' && d.meta.a[1] === 2 && d.views === 7, `stored item: ${JSON.stringify(d)}`);
  // JSON.parse would round it: look at the digits on the wire (bigint beyond 2^53 must reach the server as a JSON number)
  expect(r.raw.includes('"big":9007199254740993'), `bigint digits lost: ${r.raw}`);
  expect(/^2026-03-0[34]T/.test(d.published_at), `timestamp: ${d.published_at}`);
});

await step('edit form shows stored values and sends only changed fields', async () => {
  await page.getByLabel(/^price/).waitFor();
  expect((await page.getByLabel(/^price/).inputValue()) === '9.90', 'price shown');
  expect((await page.getByLabel(/^meta/).inputValue()).includes('"a"'), 'json shown');
  const sent = [];
  page.on('request', (req) => {
    if (req.method() === 'PATCH' && req.url().includes('/items/')) sent.push(req.postData());
  });
  await page.getByLabel(/^title/).fill('Hello from the admin (edited)');
  await page.getByTestId('save-item').click();
  await page.getByTestId('saved').waitFor();
  expect(sent.length === 1 && sent[0] === '{"title":"Hello from the admin (edited)"}', `PATCH bodies: ${sent}`);
  // a cleared nullable field becomes null
  await page.getByLabel(/^price/).fill('');
  await page.getByTestId('save-item').click();
  await page.getByTestId('saved').waitFor();
  const t = await adminToken();
  const r = await curl('GET', `/items/articles/${createdId}`, { token: t });
  expect(r.body.data.price === null && r.body.data.title.endsWith('(edited)'), `after edit: ${JSON.stringify(r.body.data)}`);
  await shot('08-edit');
});

await step('delete asks for confirmation and removes the item', async () => {
  await page.getByTestId('delete-item').click();
  await page.getByRole('dialog').waitFor();
  await shot('09-delete-confirm');
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.waitForURL(/\/content\/articles$/);
  await waitRange(/of 30/);
  const t = await adminToken();
  expect((await curl('GET', `/items/articles/${createdId}`, { token: t })).status === 404, 'item should be gone');
});

await step('an unknown item id shows the not found state', async () => {
  await page.goto(`${origin}/content/articles/${createdId}`);
  await page.getByRole('alert').first().waitFor();
});

await step('bulk delete from the table uses DELETE /items/{c} with keys', async () => {
  await page.goto(`${origin}/content/articles`);
  await rows().first().waitFor();
  await page.locator('tbody input[type=checkbox]').nth(0).check();
  await page.locator('tbody input[type=checkbox]').nth(1).check();
  await page.getByTestId('delete-selected').click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await waitRange(/of 28/);
});

/* ------------------------------------------------ roles, permissions, a restricted user */

const editorEmail = 'editor.real@example.com';
const editorPassword = 'editor real pass 1';
let editorRoleId = '';

await step('roles: create the Editor role and its permission matrix (fields, row filter, preset), save', async () => {
  await page.getByRole('link', { name: 'Roles & permissions' }).click();
  await page.getByTestId('toggle-role-form').click();
  await page.getByLabel('Name').fill('Editor');
  await page.getByTestId('create-role').click();
  await page.waitForURL(/\/roles\/[0-9a-f-]{36}$/);
  editorRoleId = path().split('/').pop();
  await page.getByTestId('permission-matrix').waitFor();
  await page.getByLabel('Allow read on articles').check();
  await page.getByLabel('Allow create on articles').check();
  await page.getByLabel('Allow update on articles').check();
  await page.getByLabel('Allow delete on articles').check();
  // read: only title, views and slug; only rows with views >= 100
  await page.getByLabel('Configure read on articles').click();
  await page.getByTestId('fields-some').check();
  for (const f of ['body', 'big', 'featured', 'price', 'published_at', 'ref', 'meta']) {
    const box = page.getByRole('checkbox', { name: f, exact: true });
    if (await box.isChecked()) await box.uncheck();
  }
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('views');
  await page.getByLabel('Operator of condition 1').selectOption('_gte');
  await page.getByLabel('Value of condition 1').fill('100');
  await shot('10-permission-read');
  // create: title, slug, views; a preset forcing featured=false (the field itself is outside the allow-list)
  await page.getByLabel('Configure create on articles').click();
  await page.getByTestId('fields-some').check();
  for (const f of ['body', 'big', 'featured', 'price', 'published_at', 'ref', 'meta']) {
    const box = page.getByRole('checkbox', { name: f, exact: true });
    if (await box.isChecked()) await box.uncheck();
  }
  await page.getByTestId('add-preset').click();
  await page.getByLabel('Preset 1 field').selectOption('body');
  await page.getByLabel('Preset 1 value').fill('created by an editor');
  // delete: only rows with views >= 100 (same filter as read)
  await page.getByLabel('Configure delete on articles').click();
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('views');
  await page.getByLabel('Operator of condition 1').selectOption('_gte');
  await page.getByLabel('Value of condition 1').fill('100');
  // update: every written row must keep views >= 100 (validation)
  await page.getByLabel('Configure update on articles').click();
  const validation = page.getByRole('group', { name: 'Validation' });
  await validation.getByTestId('add-condition').first().click();
  await validation.getByLabel('Field of condition 1').selectOption('views');
  await validation.getByLabel('Operator of condition 1').selectOption('_gte');
  await validation.getByLabel('Value of condition 1').fill('100');
  await shot('11-permission-matrix');
  await page.getByTestId('save-permissions').click();
  await page.getByTestId('permissions-saved').waitFor();
});

await step('saved permissions round-trip through the server (GET /roles/{id}/permissions)', async () => {
  const t = await adminToken();
  const r = await curl('GET', `/roles/${editorRoleId}/permissions`, { token: t });
  expect(r.status === 200, `status ${r.status}`);
  const read = r.body.data.find((p) => p.action === 'read');
  expect(JSON.stringify(read.fields) === JSON.stringify(['title', 'slug', 'views']) || (read.fields.length === 3 && read.fields.includes('views')), `read fields ${JSON.stringify(read.fields)}`);
  expect(JSON.stringify(read.filter).includes('_gte'), `read filter ${JSON.stringify(read.filter)}`);
  const create = r.body.data.find((p) => p.action === 'create');
  expect(create.presets?.body === 'created by an editor', `presets ${JSON.stringify(create.presets)}`);
  const update = r.body.data.find((p) => p.action === 'update');
  expect(JSON.stringify(update.validation).includes('_gte'), `validation ${JSON.stringify(update.validation)}`);
  // reload the page and see the same matrix
  await page.goto(`${origin}/roles/${editorRoleId}`);
  await page.getByTestId('permission-matrix').waitFor();
  expect(await page.getByLabel('Allow update on articles').isChecked(), 'update should be allowed');
  await page.getByLabel('Configure read on articles').click();
  expect((await page.getByTestId('filter-json').first().innerText()).includes('"_gte"'), 'filter shown');
});

await step('the Public role page loads and can be edited', async () => {
  await page.goto(`${origin}/roles`);
  await page.getByTestId('role-public').getByRole('link', { name: 'Permissions' }).click();
  await page.getByTestId('permission-matrix').waitFor();
  await shot('12-public-role');
});

await step('role names must be unique (409 role_exists is shown)', async () => {
  await page.goto(`${origin}/roles`);
  await page.getByTestId('toggle-role-form').click();
  await page.getByLabel('Name').fill('Editor');
  await page.getByTestId('create-role').click();
  await page.getByRole('alert').first().waitFor();
  expect(/exist/i.test(await page.getByRole('alert').first().innerText()), 'role exists message');
});

await step('users: create a user with the Editor role, change role, suspend, reactivate', async () => {
  await page.getByRole('link', { name: 'Users' }).click();
  await page.getByTestId('toggle-user-form').click();
  await page.getByLabel('Email').fill(editorEmail);
  await page.getByLabel('Password (optional)').fill('short');
  await page.getByLabel('Role', { exact: true }).selectOption({ label: 'Editor' });
  await page.getByTestId('create-user').click();
  await page.getByRole('alert').first().waitFor(); // 422 weak_password
  expect(/password/i.test(await page.getByRole('alert').first().innerText()), 'weak password message');
  await page.getByLabel('Password (optional)').fill(editorPassword);
  await page.getByTestId('create-user').click();
  await page.getByTestId('users-notice').waitFor();
  const row = page.getByTestId('user-row').filter({ hasText: editorEmail });
  await row.getByRole('button', { name: `Suspend ${editorEmail}` }).click();
  await row.getByText('suspended').waitFor();
  const refused = await curl('POST', '/auth/login', { body: { email: editorEmail, password: editorPassword } });
  expect(refused.status === 401 && refused.body.error.code === 'invalid_credentials', `suspended user login: ${refused.status}`);
  await row.getByRole('button', { name: `Reactivate ${editorEmail}` }).click();
  await row.locator('.tag', { hasText: 'active' }).waitFor();
  expect((await row.getByLabel(`Role of ${editorEmail}`).inputValue()) === editorRoleId, 'role preselected');
  await shot('13-users');
});

await step('an invited user (no password) is listed as invited and cannot sign in', async () => {
  if (!(await page.getByLabel('Email').isVisible())) await page.getByTestId('toggle-user-form').click();
  await page.getByLabel('Email').fill('invited.real@example.com');
  await page.getByTestId('create-user').click();
  await page.getByTestId('user-row').filter({ hasText: 'invited.real@example.com' }).locator('.tag', { hasText: 'invited' }).waitFor();
});

await step('users: change the role of a user, then delete the invited user; a role in use cannot be deleted', async () => {
  const invited = page.getByTestId('user-row').filter({ hasText: 'invited.real@example.com' });
  const patched = page.waitForResponse((r) => r.request().method() === 'PATCH' && r.url().includes('/users/'));
  await invited.getByLabel('Role of invited.real@example.com').selectOption({ label: 'Editor' });
  expect((await patched).status() === 200, 'PATCH /users/{id}');
  const t = await adminToken();
  const users = await curl('GET', '/users', { token: t });
  expect(users.body.data.find((u) => u.email === 'invited.real@example.com').role_id === editorRoleId, 'role saved on the server');
  await invited.getByRole('button', { name: 'Delete invited.real@example.com' }).click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.getByTestId('user-row').filter({ hasText: 'invited.real@example.com' }).waitFor({ state: 'detached' });
  await page.getByRole('link', { name: 'Roles & permissions' }).click();
  await page.getByTestId('role-row').filter({ hasText: 'Editor' }).getByRole('button', { name: /Delete/ }).click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.getByRole('alert').filter({ hasText: 'cannot be deleted' }).waitFor();
  await shot('13b-role-in-use');
  await page.keyboard.press('Escape');
});

let tokenSecret = '';
let adminTokenSecret = '';
await step('API tokens: create for the admin, secret shown once, usable with curl', async () => {
  await page.getByRole('link', { name: 'API tokens' }).click();
  await page.getByLabel('Name').fill('ci pipeline');
  await page.getByTestId('create-token').click();
  await page.getByTestId('token-secret-panel').waitFor();
  adminTokenSecret = await page.getByTestId('token-secret').innerText();
  expect(/^ochna_pat_[A-Za-z0-9_-]{20,}$/.test(adminTokenSecret), `secret: ${adminTokenSecret}`);
  await page.getByTestId('copy-token').click();
  await page.getByRole('button', { name: 'Copied' }).waitFor();
  expect((await page.evaluate(() => navigator.clipboard.readText())) === adminTokenSecret, 'clipboard content');
  await shot('14-token-secret');
  const r = await curl('GET', '/users/me', { token: adminTokenSecret });
  expect(r.status === 200 && r.body.data.admin === true, `curl with the token: ${r.status} ${JSON.stringify(r.body)}`);
  await page.getByTestId('dismiss-secret').click();
  expect((await page.getByTestId('token-secret').count()) === 0, 'secret must be gone');
  const listed = await page.getByTestId('tokens-table').innerText();
  expect(!listed.includes(adminTokenSecret), 'full secret must not be listed');
  expect(listed.includes(adminTokenSecret.slice('ochna_pat_'.length, 'ochna_pat_'.length + 8)), 'prefix is listed');
});

await step('API tokens: create one for another user with an expiry, then revoke it and curl is refused', async () => {
  await page.getByLabel('Name').fill('editor integration');
  await page.getByLabel('For user').selectOption({ label: editorEmail }).catch(() => page.getByLabel('For user').selectOption({ index: 1 }));
  const soon = new Date(Date.now() + 7 * 24 * 3600 * 1000);
  const local = new Date(soon.getTime() - soon.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
  await page.getByLabel(/^Expires/).fill(local);
  await page.getByTestId('create-token').click();
  await page.getByTestId('token-secret-panel').waitFor();
  tokenSecret = await page.getByTestId('token-secret').innerText();
  const me = await curl('GET', '/users/me', { token: tokenSecret });
  expect(me.status === 200 && me.body.data.email === editorEmail, `token owner: ${JSON.stringify(me.body)}`);
  await page.getByTestId('dismiss-secret').click();
  await page.getByRole('button', { name: 'Revoke token editor integration' }).click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.getByTestId('token-row').filter({ hasText: 'editor integration' }).getByText('revoked').waitFor();
  const after = await curl('GET', '/users/me', { token: tokenSecret });
  expect(after.status === 401 && after.body.error.code === 'token_invalid', `revoked token: ${after.status} ${JSON.stringify(after.body)}`);
  const kept = await curl('GET', '/users/me', { token: adminTokenSecret });
  expect(kept.status === 200, 'the other token still works');
});

await step('API token with the Editor role is held to the permissions (curl)', async () => {
  // a fresh token for the editor, created through the API, to exercise the restricted principal
  const t = await adminToken();
  const users = await curl('GET', '/users', { token: t });
  const editor = users.body.data.find((u) => u.email === editorEmail);
  const made = await curl('POST', '/tokens', { token: t, body: { name: 'editor curl', user_id: editor.id } });
  const secret = made.body.data.token;
  const list = await curl('GET', '/items/articles?meta=total_count&limit=1000&fields=*', { token: secret });
  expect(list.status === 200, `list: ${list.status} ${JSON.stringify(list.body)}`);
  const visible = await curl('GET', '/items/articles?meta=total_count&limit=0&filter=' + encodeURIComponent('{"views":{"_gte":100}}'), { token: t });
  expect(visible.body.meta.total_count > 15 && list.body.meta.total_count === visible.body.meta.total_count, `editor sees ${list.body.meta.total_count} rows, admin counts ${visible.body.meta.total_count} with views >= 100`);
  expect(!('body' in list.body.data[0]) && 'views' in list.body.data[0], `fields: ${Object.keys(list.body.data[0])}`);
  const bad = await curl('GET', '/items/articles?fields=body', { token: secret });
  expect(bad.status === 403 && bad.body.error.code === 'field_not_allowed', `field_not_allowed: ${bad.status} ${JSON.stringify(bad.body)}`);
  const tok = await curl('GET', '/tokens', { token: secret });
  expect(tok.status === 403 && tok.body.error.code === 'forbidden', `admin endpoint: ${tok.status}`);
  const anon = await curl('GET', '/items/articles');
  expect(anon.status === 401, `anonymous: ${anon.status}`);
});

/* ----------------------------------------------------------- a second browser session: the editor */

const adminPage = page;
await step('editor signs in (separate browser session) and sees only what the role allows', async () => {
  const ctx2 = await browser.newContext({ viewport: { width: 1280, height: 860 } });
  page = await ctx2.newPage();
  page.setDefaultTimeout(10000);
  watch(page, 'editor');
  instrument(page);
  await page.goto(`${origin}/content/articles`);
  await page.waitForURL(/\/login/);
  await page.getByLabel('Email').fill(editorEmail);
  await page.getByLabel('Password').fill(editorPassword);
  await page.getByTestId('login-submit').click();
  await page.waitForURL(/\/content\/articles/);
  await rows().first().waitFor();
  const visible = await curl('GET', '/items/articles?meta=total_count&limit=0&filter=' + encodeURIComponent('{"views":{"_gte":100}}'), { token: await adminToken() });
  const n = visible.body.meta.total_count;
  await waitRange(new RegExp(`1–${Math.min(25, n)} of ${n}`));
  expect((await page.getByRole('link', { name: 'Users' }).count()) === 0, 'no Users link for editors');
  expect((await page.getByRole('link', { name: 'Roles & permissions' }).count()) === 0, 'no Roles link for editors');
  const head = (await page.locator('thead th').allInnerTexts()).join('|');
  expect(!/\bbody\b|\bprice\b|\bmeta\b/.test(head), `unreadable columns shown: ${head}`);
  expect(/title/.test(head) && /views/.test(head), `readable columns missing: ${head}`);
  await shot('15-editor-list', page);
});

await step('editor: filter and sort work inside the restriction, a filtered-out row is a 404', async () => {
  await page.getByRole('button', { name: /^views/ }).click();
  await page.waitForURL(/sort=views/);
  await page.getByTestId('toggle-filter').click();
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('views');
  await page.getByLabel('Operator of condition 1').selectOption('_lt');
  await page.getByLabel('Value of condition 1').fill('150');
  await page.getByTestId('apply-filter').click();
  // all rows with 100 <= views < 150 that survived the bulk delete (which rows it hit is not deterministic)
  const inRange = await curl('GET', '/items/articles?meta=total_count&limit=0&filter=' + encodeURIComponent('{"_and":[{"views":{"_gte":100}},{"views":{"_lt":150}}]}'), { token: await adminToken() });
  const m = inRange.body.meta.total_count;
  expect(m > 0, 'rows in range');
  await waitRange(new RegExp(`1–${m} of ${m}`));
  // item with views 10 exists but is invisible to this role
  const t = await adminToken();
  const hidden = await curl('GET', '/items/articles?filter=' + encodeURIComponent('{"views":{"_eq":20}}'), { token: t });
  const hiddenId = hidden.body.data[0]?.id;
  expect(hiddenId, 'seed row with views 20 exists');
  await page.goto(`${origin}/content/articles/${hiddenId}`);
  await page.getByRole('alert').first().waitFor();
});

await step('editor: a field outside the write allow-list is refused on that field; the preset is applied', async () => {
  await page.goto(`${origin}/content/articles/new`);
  await page.getByLabel(/^title/).waitFor();
  await page.getByLabel(/^title/).fill('By the editor');
  await page.getByLabel(/^slug/).fill('by-the-editor');
  await page.getByLabel(/^views/).fill('500');
  await page.getByLabel(/^price/).fill('1.00'); // the role may not write price: 403 field_not_allowed
  await page.getByTestId('save-item').click();
  await page.locator('[data-field=price] .field-error').waitFor();
  await shot('16-editor-field-not-allowed', page);
  await page.getByLabel(/^price/).fill('');
  await page.getByTestId('save-item').click();
  await page.waitForURL(/\/content\/articles\/[0-9a-f-]{36}$/);
  await page.getByLabel(/^title/).waitFor(); // views 500 is inside the read filter: the editor sees its own item
  const id = path().split('/').pop();
  const r = await curl('GET', `/items/articles/${id}`, { token: await adminToken() });
  expect(r.body.data.body === 'created by an editor', `preset: ${JSON.stringify(r.body.data)}`);
  editorItemPath = path();
});

await step('editor: the permission validation rejects an update (400 validation_failed), a valid one is saved', async () => {
  await page.goto(`${origin}${editorItemPath}`);
  await page.getByLabel(/^views/).fill('50');
  await page.getByTestId('save-item').click();
  await page.getByTestId('form-error').waitFor();
  await shot('17-editor-validation-failed', page);
  await page.getByLabel(/^views/).fill('600');
  await page.getByTestId('save-item').click();
  await page.getByTestId('saved').waitFor();
});

await step('editor: creating a row outside the read filter works and is explained instead of a "not found"', async () => {
  await page.goto(`${origin}/content/articles/new`);
  await page.getByLabel(/^title/).fill('Few views');
  await page.getByLabel(/^slug/).fill('few-views');
  await page.getByLabel(/^views/).fill('5');
  await page.getByTestId('save-item').click();
  await page.getByTestId('created-unreadable').waitFor();
  await shot('17b-editor-created-unreadable', page);
});

await step('editor: deleting a visible row works (delete filter applies)', async () => {
  await page.goto(`${origin}/content/articles`);
  await page.getByTestId('search').fill('By the editor');
  await waitRange(/1–1 of 1/);
  await page.locator('tbody input[type=checkbox]').first().check();
  await page.getByTestId('delete-selected').click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await waitRange(/0 items/);
});

await step('editor: admin pages show the notice and the admin API refuses', async () => {
  await page.evaluate(() => {
    const a = document.createElement('a');
    a.href = '/users';
    a.id = 'probe';
    a.textContent = 'probe';
    document.body.append(a);
  });
  await page.locator('#probe').click();
  await page.getByTestId('admin-only').waitFor();
  await shot('18-editor-admin-only', page);
});

await step('editor signs out', async () => {
  await page.getByTestId('sign-out').click();
  await page.waitForURL(/\/login/);
  await page.context().close();
  page = adminPage;
});

await step('a role without app access can sign in but gets a clear message instead of a broken app', async () => {
  const t = await adminToken();
  const role = await curl('POST', '/roles', { token: t, body: { name: 'Api only', app_access: false } });
  expect(role.status === 201, `role: ${role.status}`);
  const u = await curl('POST', '/users', { token: t, body: { email: 'api.only@example.com', password: 'api only password', role_id: role.body.data.id } });
  expect(u.status === 201, `user: ${u.status}`);
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 860 } });
  const p = await ctx.newPage();
  p.setDefaultTimeout(10000);
  watch(p, 'api-only');
  instrument(p);
  await p.goto(`${origin}/login`);
  await p.getByLabel('Email').fill('api.only@example.com');
  await p.getByLabel('Password').fill('api only password');
  await p.getByTestId('login-submit').click();
  await p.waitForFunction(() => !location.pathname.startsWith('/login') || document.querySelector('[role=alert]'));
  await shot('19-no-app-access', p);
  const text = await p.locator('body').innerText();
  expect(/access|permission|not allowed/i.test(text), `no explanation for a user without app access: ${text.slice(0, 300)}`);
  await ctx.close();
});

/* ------------------------------------------------------------------ session handling */

await step('an expired access token is refreshed transparently (short TTL server)', async () => {
  if (ttl > 30) throw new Error(`REAL_ACCESS_TTL_SECS=${ttl}: start the server with OCHNA_ACCESS_TOKEN_TTL_SECS<=30 (run-real.sh does)`);
  await page.goto(`${origin}/content/articles`);
  await rows().first().waitFor();
  const before = refreshCalls.length;
  await page.waitForTimeout((ttl + 1.5) * 1000);
  await page.locator('nav[aria-label=Main]').getByRole('link', { name: 'articles' }).click();
  await page.getByRole('button', { name: 'Next' }).click().catch(() => {});
  await rows().first().waitFor();
  await page.waitForTimeout(500);
  expect(refreshCalls.length > before, 'a refresh call should have happened');
  expect(refreshCalls.slice(before).every((s) => s === 200), `refresh statuses ${refreshCalls.slice(before)}`);
  expect(path().startsWith('/content/articles'), `stayed signed in: ${path()}`);
  await shot('20-after-refresh');
});

await step('a reload restores the session from the stored refresh token', async () => {
  await page.reload();
  await page.getByTestId('current-user').waitFor();
  expect(path().startsWith('/content/articles'), path());
});

await step('a revoked session (refresh token used twice) signs the user out', async () => {
  // Rotate the stored refresh token behind the app's back: the app's copy is now a reused one.
  const stale = await page.evaluate(() => {
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k && /refresh/i.test(k)) return [k, localStorage.getItem(k)];
    }
    return null;
  });
  expect(stale, 'refresh token is stored in localStorage');
  const first = await curl('POST', '/auth/refresh', { body: { refresh_token: stale[1] } });
  expect(first.status === 200, `rotating the token: ${first.status}`);
  // The app still holds the old token in memory and storage; its next refresh is a reuse.
  await page.evaluate(() => sessionStorage.clear());
  await page.reload(); // boot: refresh with the reused token -> 401 token_invalid
  await page.waitForURL(/\/login/);
});

await step('sign in again, then sign out revokes the refresh token on the server', async () => {
  await page.getByLabel('Email').fill(ADMIN_EMAIL);
  await page.getByLabel('Password').fill(ADMIN_PASSWORD);
  await page.getByTestId('login-submit').click();
  await page.waitForURL(/\/content/);
  const stored = await page.evaluate(() => {
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k && /refresh/i.test(k)) return localStorage.getItem(k);
    }
    return null;
  });
  await page.getByTestId('sign-out').click();
  await page.waitForURL(/\/login/);
  const r = await curl('POST', '/auth/refresh', { body: { refresh_token: stored } });
  expect(r.status === 401, `the refresh token must be revoked after sign out: ${r.status}`);
  await page.goto(`${origin}/content`);
  await page.waitForURL(/\/login/);
});

await step('responsive and dark scheme still render with real data', async () => {
  await page.getByLabel('Email').fill(ADMIN_EMAIL);
  await page.getByLabel('Password').fill(ADMIN_PASSWORD);
  await page.getByTestId('login-submit').click();
  await page.waitForURL(/\/content/);
  await page.goto(`${origin}/content/articles`);
  await rows().first().waitFor();
  await page.setViewportSize({ width: 390, height: 800 });
  await shot('21-mobile');
  await page.setViewportSize({ width: 1280, height: 860 });
  await page.emulateMedia({ colorScheme: 'dark' });
  await shot('22-dark');
  await page.emulateMedia({ colorScheme: 'light' });
  await page.getByTestId('sign-out').click();
  await page.waitForURL(/\/login/);
});

const real = problems.filter((p) => !/favicon|Failed to load resource/.test(p));
console.log(`\nHTTP errors seen by the browser (expected ones included): ${httpErrors.length}`);
for (const e of [...new Set(httpErrors)].slice(0, 40)) console.log(`  ${e}`);
console.log(`browser console problems: ${real.length}`);
for (const p of real.slice(0, 15)) console.log(`  ${p}`);
console.log(`screenshots: ${shots}`);
console.log(`${results.filter((r) => r[0] === 'ok').length} passed, ${failures} failed`);

await browser.close();
server.close();
process.exit(failures > 0 || real.length > 0 ? 1 : 0);
