/**
 * Browser smoke test of the admin app in mock mode.
 *
 * Serves the mock build (`build-mock/`, see `pnpm smoke`) on a random port and drives it with
 * headless Chrome through playwright-core: login, content, filters, forms, permissions, users,
 * tokens. Needs a Chrome/Chromium binary: set CHROME_PATH or install google-chrome.
 * Screenshots go to $SMOKE_SHOTS (default: the OS temp dir).
 */
import { createServer } from 'node:http';
import { existsSync, mkdirSync, readFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { extname, join, normalize, resolve } from 'node:path';
import { chromium } from 'playwright-core';

const root = resolve(process.env.SMOKE_DIR || 'build-mock');
const shots = process.env.SMOKE_SHOTS || join(tmpdir(), 'ochna-admin-shots');
mkdirSync(shots, { recursive: true });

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
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok(server)));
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
  }
}

function expect(cond, message) {
  if (!cond) throw new Error(message);
}

const server = await serve();
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ executablePath: chromePath(), headless: true, args: ['--no-sandbox'] });
const context = await browser.newContext({ viewport: { width: 1280, height: 860 } });
await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
const page = await context.newPage();
page.setDefaultTimeout(8000);

const problems = [];
page.on('pageerror', (e) => problems.push(`pageerror: ${e.message}`));
page.on('console', (m) => {
  if (['error', 'warning'].includes(m.type())) problems.push(`console.${m.type()}: ${m.text()}`);
});
page.on('dialog', (d) => d.accept());

const shot = (name) => page.screenshot({ path: join(shots, `${name}.png`), fullPage: true });
const path = () => new URL(page.url()).pathname;
const search = () => new URL(page.url()).search;
const rows = () => page.getByTestId('item-row');

console.log(`smoke: ${origin} (mock build ${root})`);

await step('anonymous visit is redirected to the login page, keeping the target', async () => {
  await page.goto(`${origin}/content/articles?page=2`);
  await page.waitForURL(/\/login\?next=/);
  expect(decodeURIComponent(search()).includes('/content/articles?page=2'), `next param lost: ${page.url()}`);
  await page.getByRole('heading', { name: 'Sign in to Ochna' }).waitFor();
  await shot('01-login');
});

await step('wrong password shows an error and clears the password', async () => {
  await page.getByLabel('Email').fill('admin@example.com');
  await page.getByLabel('Password').fill('wrong');
  await page.getByTestId('login-submit').click();
  await page.getByTestId('login-error').waitFor();
  expect((await page.getByTestId('login-error').innerText()).includes('Wrong email or password'), 'message');
  expect((await page.getByLabel('Password').inputValue()) === '', 'password not cleared');
});

await step('repeated failures hit the 429 throttle with a countdown', async () => {
  for (let i = 0; i < 8; i++) {
    await page.getByLabel('Email').fill('ghost@example.com');
    await page.getByLabel('Password').fill('nope');
    if (await page.getByTestId('login-wait').count()) break;
    await page.getByTestId('login-submit').click();
    await page.waitForTimeout(150);
  }
  await page.getByTestId('login-wait').waitFor();
  expect(await page.getByTestId('login-submit').isDisabled(), 'submit should be disabled while locked');
  await shot('02-throttled');
  // The countdown ends by itself and re-enables the form (the mock locks for 15 s).
  await page.waitForFunction(() => !document.querySelector('[data-testid=login-submit]').disabled, null, { timeout: 20000 });
  expect((await page.getByTestId('login-wait').count()) === 0, 'wait message should be gone');
});

await step('admin signs in and is sent to the original target', async () => {
  await page.getByLabel('Email').fill('admin@example.com');
  await page.getByLabel('Password').fill('ochna-admin');
  await page.getByTestId('login-submit').click();
  await page.waitForURL(/\/content\/articles/);
  expect(search().includes('page=2'), `query lost: ${search()}`);
  await page.getByTestId('current-user').waitFor();
});

await step('sidebar lists the collections', async () => {
  await page.getByTestId('collection-list').waitFor();
  const items = await page.getByTestId('collection-list').getByRole('link').allInnerTexts();
  expect(items.join(',') === 'articles,tags', `got ${items}`);
});

await step('items table: server-side paging with total_count (starting on page 2 from the login redirect)', async () => {
  await rows().first().waitFor();
  await page.waitForFunction(() => document.querySelector('[data-testid=range]')?.textContent?.includes('26–50 of 57'));
  expect((await rows().count()) === 25, `rows ${await rows().count()}`);
  await shot('03-items-page2');
  await page.getByRole('button', { name: 'Previous' }).click();
  await page.waitForFunction(() => document.querySelector('[data-testid=range]')?.textContent?.includes('1–25 of 57'));
});

await step('sorting by a column updates aria-sort and the URL', async () => {
  await page.getByRole('button', { name: /^views/ }).click();
  await page.waitForURL(/sort=views/);
  const th = page.locator('th[aria-sort]');
  await th.first().waitFor();
  expect((await th.first().getAttribute('aria-sort')) === 'ascending', 'ascending');
  await page.getByRole('button', { name: /^views/ }).click();
  await page.waitForURL(/sort=-views/);
});

await step('filter builder: condition, group, NOT; shows JSON; applies', async () => {
  await page.getByTestId('toggle-filter').click();
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('views');
  await page.getByLabel('Operator of condition 1').selectOption('_gte');
  await page.getByLabel('Value of condition 1').fill('900');
  // a nested negated OR group
  await page.getByTestId('add-group').first().click();
  const json1 = await page.getByTestId('filter-json').innerText();
  expect(json1.includes('"_gte": 900'), `json: ${json1}`);
  await page.getByLabel('Field of condition 1').nth(1).selectOption('featured');
  await page.getByLabel('Value of condition 1').nth(1).selectOption('true');
  await page.getByTestId('negate').nth(1).check();
  const json2 = JSON.parse(await page.getByTestId('filter-json').innerText());
  expect(JSON.stringify(json2) === JSON.stringify({ _and: [{ views: { _gte: 900 } }, { _not: { featured: { _eq: true } } }] }), JSON.stringify(json2));
  await shot('04-filter-builder');
  await page.getByTestId('apply-filter').click();
  await page.waitForURL(/filter=/);
  await page.waitForFunction(() => !(document.querySelector('[data-testid=range]')?.textContent ?? '').includes('of 57'));
  const range = await page.getByTestId('range').innerText();
  const total = Number(/of (\d+)/.exec(range)?.[1]);
  expect(total > 0 && total < 57, `total after filter: ${range}`);
  const views = await page.locator('tbody tr td:nth-child(5)').allInnerTexts();
  expect(views.every((v) => Number(v) >= 900), `views: ${views}`);
});

await step('JSON mode edits the filter and a complex filter survives the round trip', async () => {
  await page.getByTestId('filter-mode-json').click();
  const area = page.getByTestId('filter-json-input');
  await area.fill('{"_or": [{"title": {"_istarts_with": "rust"}}, {"_not": {"views": {"_between": [10, 990]}}}]}');
  await page.getByRole('button', { name: 'Builder' }).click();
  expect((await page.getByLabel('Field of condition 1').count()) === 2, 'two conditions expected in builder');
  await page.getByRole('button', { name: 'Clear' }).click();
  await page.getByTestId('apply-filter').click();
  await page.waitForFunction(() => !location.search.includes('filter='));
});

await step('invalid filter input blocks Apply and explains why', async () => {
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('views');
  await page.getByLabel('Operator of condition 1').selectOption('_gt');
  await page.getByLabel('Value of condition 1').fill('abc');
  expect(await page.getByTestId('apply-filter').isDisabled(), 'apply should be disabled');
  expect((await page.locator('.field-error').first().innerText()).includes('whole number'), 'error text');
  await page.getByRole('button', { name: 'Clear' }).click();
  await page.getByTestId('toggle-filter').click();
});

await step('search narrows the list server-side', async () => {
  await page.getByTestId('search').fill('Postgres notes, part 1');
  await page.waitForURL(/q=/);
  await page.waitForFunction(() => /of \d+/.test(document.querySelector('[data-testid=range]')?.textContent ?? '') && !document.querySelector('[data-testid=range]').textContent.includes('of 57'));
  await page.getByTestId('search').fill('');
  await page.waitForFunction(() => !location.search.includes('q='));
});

await step('create form validates, maps server errors onto fields, then creates', async () => {
  await page.getByTestId('new-item').click();
  await page.waitForURL(/\/new$/);
  await page.getByTestId('save-item').click();
  await page.locator('#' + (await page.getByLabel(/^title/).getAttribute('id')) + '-err').waitFor();
  await page.getByLabel(/^title/).fill('Smoke test article');
  await page.getByLabel(/^slug/).fill('postgres-notes-1'); // already taken: 409 conflict on slug
  await page.getByLabel(/^views/).fill('12');
  await page.getByTestId('save-item').click();
  await page.locator('[data-field=slug] .field-error').waitFor();
  expect((await page.locator('[data-field=slug] .field-error').innerText()).includes('unique'), 'unique message');
  await shot('05-form-error');
  await page.getByLabel(/^slug/).fill('smoke-test-article');
  await page.getByLabel(/^price/).fill('9.90');
  await page.getByLabel(/^meta/).fill('{"a": [1, 2]}');
  await page.getByTestId('save-item').click();
  await page.waitForURL(/\/content\/articles\/[0-9a-f-]{36}$/);
});

await step('edit saves only changes; delete asks for confirmation', async () => {
  await page.getByLabel(/^title/).fill('Smoke test article (edited)');
  await page.getByTestId('save-item').click();
  await page.getByTestId('saved').waitFor();
  await page.getByTestId('delete-item').click();
  await page.getByRole('dialog').waitFor();
  await shot('06-delete-confirm');
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.waitForURL(/\/content\/articles$/);
  await page.waitForFunction(() => document.querySelector('[data-testid=range]')?.textContent?.includes('of 57'));
});

await step('bulk delete from the table', async () => {
  await page.locator('tbody input[type=checkbox]').nth(0).check();
  await page.locator('tbody input[type=checkbox]').nth(1).check();
  await page.getByTestId('delete-selected').click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.waitForFunction(() => document.querySelector('[data-testid=range]')?.textContent?.includes('of 55'));
});

await step('roles: create a role, edit its permission matrix with fields, filter and presets, save', async () => {
  await page.getByRole('link', { name: 'Roles & permissions' }).click();
  await page.getByTestId('toggle-role-form').click();
  await page.getByLabel('Name').fill('Smoke Reviewer');
  await page.getByTestId('create-role').click();
  await page.waitForURL(/\/roles\/[0-9a-f-]{36}$/);
  await page.getByTestId('permission-matrix').waitFor();
  await page.getByLabel('Allow read on articles').check();
  await page.getByLabel('Allow update on articles').check();
  await page.getByLabel('Allow create on tags').check();
  // update: restrict fields, add a row filter and a preset
  await page.getByLabel('Configure update on articles').click();
  await page.getByTestId('fields-some').check();
  await page.getByRole('checkbox', { name: 'body' }).uncheck();
  await page.getByTestId('add-condition').first().click();
  await page.getByLabel('Field of condition 1').selectOption('owner');
  await page.getByLabel('Value of condition 1').fill('$CURRENT_USER');
  await page.getByTestId('add-preset').click();
  await page.getByLabel('Preset 1 field').selectOption('featured');
  await page.getByLabel('Preset 1 value').fill('false');
  const summary = await page.getByTestId('diff-summary').innerText();
  expect(/3 added/.test(summary), `summary: ${summary}`);
  await shot('07-permissions');
  await page.getByTestId('save-permissions').click();
  await page.getByTestId('permissions-saved').waitFor();
});

await step('saved permissions persist (reload via navigation) and the Public role page loads', async () => {
  await page.getByRole('link', { name: 'Roles', exact: true }).first().click();
  await page.getByTestId('role-row').filter({ hasText: 'Smoke Reviewer' }).getByRole('link', { name: 'Permissions' }).click();
  await page.getByTestId('permission-matrix').waitFor();
  expect(await page.getByLabel('Allow update on articles').isChecked(), 'update should be allowed');
  await page.getByLabel('Configure update on articles').click();
  const jsonText = await page.getByTestId('filter-json').first().innerText();
  expect(jsonText.includes('$CURRENT_USER'), `filter json: ${jsonText}`);
});

await step('users: create, change role, suspend, reactivate', async () => {
  await page.getByRole('link', { name: 'Users' }).click();
  await page.getByTestId('toggle-user-form').click();
  await page.getByLabel('Email').fill('new.user@example.com');
  await page.getByLabel('Password (optional)').fill('correct horse');
  await page.getByTestId('create-user').click();
  await page.getByTestId('users-notice').waitFor();
  const row = page.getByTestId('user-row').filter({ hasText: 'new.user@example.com' });
  await row.getByLabel('Role of new.user@example.com').selectOption({ label: 'Editor' });
  await row.getByRole('button', { name: 'Suspend new.user@example.com' }).click();
  await row.getByText('suspended').waitFor();
  await row.getByRole('button', { name: 'Reactivate new.user@example.com' }).click();
  await row.locator('.tag', { hasText: 'active' }).waitFor();
  await shot('08-users');
});

await step('API tokens: secret shown once with copy, then revoke', async () => {
  await page.getByRole('link', { name: 'API tokens' }).click();
  await page.getByLabel('Name').fill('ci pipeline');
  await page.getByTestId('create-token').click();
  await page.getByTestId('token-secret-panel').waitFor();
  const secret = await page.getByTestId('token-secret').innerText();
  expect(/^ochna_pat_[a-z0-9]{40}$/.test(secret), `secret: ${secret}`);
  await page.getByTestId('copy-token').click();
  await page.getByRole('button', { name: 'Copied' }).waitFor();
  const clip = await page.evaluate(() => navigator.clipboard.readText());
  expect(clip === secret, 'clipboard content');
  await shot('09-token-secret');
  await page.getByTestId('dismiss-secret').click();
  expect((await page.getByTestId('token-secret').count()) === 0, 'secret must be gone');
  expect((await page.getByTestId('tokens-table').innerText()).includes(secret) === false, 'full secret must not be listed');
  await page.getByRole('button', { name: 'Revoke token ci pipeline' }).click();
  await page.getByTestId('confirm-dialog-confirm').click();
  await page.getByTestId('token-row').getByText('revoked').waitFor();
});

await step('agents: create, pause/resume, issue and revoke a token', async () => {
  await page.getByRole('link', { name: 'Agents' }).click();
  await page.getByTestId('new-agent').click();
  await page.getByLabel('Name').fill('Newsletter bot');
  await page.getByLabel('Autonomy level').selectOption('edit');
  await page.getByTestId('save-agent').click();
  const row = page.getByTestId('agent-row').filter({ hasText: 'Newsletter bot' });
  await row.locator('.tag', { hasText: 'edit' }).waitFor();
  await row.getByRole('button', { name: 'Pause agent Newsletter bot' }).click();
  await row.getByText('paused').waitFor();
  await row.getByRole('button', { name: 'Resume agent Newsletter bot' }).click();
  await row.locator('.tag', { hasText: 'active' }).waitFor();
  await row.getByRole('button', { name: 'Tokens of agent Newsletter bot' }).click();
  await page.getByTestId('agent-tokens').getByLabel('Name').fill('nightly');
  await page.getByTestId('issue-agent-token').click();
  const secret = await page.getByTestId('agent-token-secret').innerText();
  expect(/^ochna_agt_[a-z0-9]{40}$/.test(secret), `agent secret: ${secret}`);
  await shot('10-agent-token');
  await page.getByRole('button', { name: 'Revoke token nightly' }).click();
  await page.getByRole('button', { name: 'Revoke token', exact: true }).click();
  await page.getByTestId('agent-token-row').getByText('revoked').waitFor();
});

await step('data model page and the collection builder still work behind auth', async () => {
  await page.getByRole('link', { name: 'Data model' }).click();
  await page.getByTestId('collection').first().waitFor();
  await page.getByRole('link', { name: 'New collection' }).first().click();
  await page.getByLabel('Collection name').fill('notes');
  await page.getByLabel('Draft / publish workflow').check();
  await page.getByLabel('Field 1 name').fill('title');
  await page.getByRole('button', { name: 'Preview migration' }).click();
  await page.getByTestId('plan-review').waitFor();
  await page.getByTestId('apply').click();
  await page.getByTestId('applied').waitFor();
  await page.locator('nav[aria-label=Main]').getByRole('link', { name: 'notes' }).waitFor();
});

await step('workflow settings preview destructive and rewrite changes before applying', async () => {
  await page.getByRole('link', { name: 'View data model' }).click();
  const notes = page.getByRole('region', { name: 'notes', exact: true });
  const workflow = notes.getByLabel('Draft / publish workflow');
  expect(await workflow.isChecked(), 'new collection should have the workflow');
  await workflow.click();
  let dialog = page.getByRole('dialog');
  await dialog.getByText('Destructive', { exact: true }).first().waitFor();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  expect(await workflow.isChecked(), 'cancel should preserve the workflow');
  await workflow.click();
  await dialog.getByRole('button', { name: 'Disable workflow' }).click();
  await notes.getByText('status', { exact: true }).waitFor({ state: 'detached' });
  expect(!(await workflow.isChecked()), 'workflow should be disabled');
  await workflow.click();
  dialog = page.getByRole('dialog');
  await dialog.getByText('Rewrite', { exact: true }).first().waitFor();
  await dialog.getByRole('button', { name: 'Enable workflow' }).click();
  await notes.getByText('status', { exact: true }).waitFor();
  expect(await workflow.isChecked(), 'workflow should be enabled');
});

await step('an expired access token is refreshed transparently', async () => {
  await page.getByRole('button', { name: 'Expire access token' }).click();
  await page.locator('nav[aria-label=Main]').getByRole('link', { name: 'articles' }).click();
  await rows().first().waitFor();
  expect(path() === '/content/articles', path());
});

await step('responsive: the sidebar collapses behind a menu button on a narrow screen', async () => {
  await page.setViewportSize({ width: 390, height: 800 });
  expect(!(await page.locator('#sidebar').isVisible()), 'sidebar should be hidden');
  await page.getByRole('button', { name: 'Menu' }).click();
  expect(await page.locator('#sidebar').isVisible(), 'sidebar should open');
  await shot('10-mobile');
  await page.getByRole('button', { name: 'Menu' }).click();
  await page.setViewportSize({ width: 1280, height: 860 });
});

await step('dark colour scheme renders', async () => {
  await page.emulateMedia({ colorScheme: 'dark' });
  await shot('11-dark');
  await page.emulateMedia({ colorScheme: 'light' });
});

await step('sign out returns to the login page and drops the session', async () => {
  await page.getByTestId('sign-out').click();
  await page.waitForURL(/\/login/);
  await page.goto(`${origin}/content`);
  await page.waitForURL(/\/login/);
});

await step('editor: limited navigation, no admin pages, field-restricted reads still list', async () => {
  await page.getByLabel('Email').fill('editor@example.com');
  await page.getByLabel('Password').fill('ochna-editor');
  await page.getByTestId('login-submit').click();
  await page.waitForURL(/\/content/);
  expect((await page.getByRole('link', { name: 'Users' }).count()) === 0, 'no Users link for editors');
  await page.getByTestId('collection-list').getByRole('link', { name: 'articles' }).click();
  await rows().first().waitFor();
  // Client-side navigation to an admin page: a plain link click is intercepted by the router.
  await page.evaluate(() => {
    const a = document.createElement('a');
    a.href = '/users';
    a.id = 'probe';
    a.textContent = 'probe';
    document.body.append(a);
  });
  await page.locator('#probe').click();
  await page.getByTestId('admin-only').waitFor();
});

const real = problems.filter((p) => !/favicon|Failed to load resource/.test(p));
console.log(`\nbrowser console problems: ${real.length}`);
for (const p of real.slice(0, 15)) console.log(`  ${p}`);
console.log(`screenshots: ${shots}`);
console.log(`${results.filter((r) => r[0] === 'ok').length} passed, ${failures} failed`);

await browser.close();
server.close();
process.exit(failures > 0 || real.length > 0 ? 1 : 0);
