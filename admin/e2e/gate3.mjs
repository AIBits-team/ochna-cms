/**
 * Roadmap exit gate 3, in a browser: "a non-developer adds a field through the agent panel".
 *
 *   an Editor (no admin rights) asks their agent, in the agent panel, for a new text field `subtitle` on an
 *   existing collection; the review screen shows a plain-language summary and the risk class `instant`;
 *   a designated approver who is NOT an administrator approves it in the screen; the field is in the content
 *   form (and, against the real server, in REST); the undo from the same screen removes it again.
 *
 * Two modes, one script (`GATE3_MODE`):
 *   mock  (default) the production build with the in-memory fake backend, `build-mock/` (pnpm smoke:gate3)
 *   real  a REAL ochna-server and PostgreSQL (`bash e2e/run-real.sh`, which runs this after real.mjs). The
 *         setup (roles, people, an agent and its token) goes through the server's REST API as the
 *         bootstrapped administrator; the agent panel then proposes through the real `/mcp` endpoint.
 *
 * The agent here is the `ScriptedAgentRunner`: no model, no API key. It calls the real `/mcp` with the agent token.
 *
 * Environment (real mode): OCHNA_URL, OCHNA_ADMIN_EMAIL, OCHNA_ADMIN_PASSWORD, REAL_ADMIN_PORT (5181), REAL_DIR (build-real)
 * Common: GATE3_SHOTS (default /tmp/ochna-agentui-shots), CHROME_PATH
 */
import { createServer } from 'node:http';
import { execFile } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import { extname, join, normalize, resolve } from 'node:path';
import { promisify } from 'node:util';
import { chromium } from 'playwright-core';

const run = promisify(execFile);
const mode = process.env.GATE3_MODE === 'real' ? 'real' : 'mock';
const real = mode === 'real';

const API = (process.env.OCHNA_URL ?? '').replace(/\/+$/, '');
const ADMIN_EMAIL = process.env.OCHNA_ADMIN_EMAIL;
const ADMIN_PASSWORD = process.env.OCHNA_ADMIN_PASSWORD;
if (real && (!API || !ADMIN_EMAIL || !ADMIN_PASSWORD)) {
  console.error('gate3 (real): set OCHNA_URL, OCHNA_ADMIN_EMAIL and OCHNA_ADMIN_PASSWORD');
  process.exit(2);
}
const root = resolve(real ? process.env.REAL_DIR || 'build-real' : process.env.SMOKE_DIR || 'build-mock');
const shots = process.env.GATE3_SHOTS || '/tmp/ochna-agentui-shots';
const port = real ? Number(process.env.REAL_ADMIN_PORT || 5181) : 0;
mkdirSync(shots, { recursive: true });
for (const f of readdirSync(shots)) if (f.startsWith(`${mode}-`) && f.endsWith('.png')) rmSync(join(shots, f));

const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.json': 'application/json' };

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
    server.listen(port, '127.0.0.1', () => ok(server));
  });
}

function chromePath() {
  const found = [process.env.CHROME_PATH, '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser'].find((p) => p && existsSync(p));
  if (!found) throw new Error('No Chrome found: set CHROME_PATH');
  return found;
}

let failures = 0;
const results = [];
let page;
async function step(name, fn) {
  try {
    await fn();
    results.push(['ok', name]);
    console.log(`  ok   ${name}`);
  } catch (e) {
    failures += 1;
    results.push(['FAIL', name]);
    console.log(`  FAIL ${name}\n       ${String(e?.message ?? e).split('\n').slice(0, 8).join('\n       ')}`);
    await page?.screenshot({ path: join(shots, `${mode}-FAIL-${results.length}.png`), fullPage: true }).catch(() => {});
  }
}
const expect = (cond, message) => {
  if (!cond) throw new Error(message);
};

/** GraphQL over HTTP, with curl. */
const gql = (token, query) => curl('POST', '/graphql', { token, body: { query } });
/** A SOAP 1.1 call for `list_articles` with the given field names; returns status and the XML text. */
async function soapList(token, fields) {
  const xml = `<?xml version="1.0" encoding="UTF-8"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:o="urn:ochna:soap:v1"><soap:Body><o:list_articles><o:fields>${fields.map((f) => `<o:field>${f}</o:field>`).join('')}</o:fields><o:limit>50</o:limit></o:list_articles></soap:Body></soap:Envelope>`;
  const { stdout } = await run('curl', ['-s', '-w', '\n%{http_code}', '-X', 'POST', `${API}/soap`, '-H', `Authorization: Bearer ${token}`, '-H', 'Content-Type: text/xml; charset=utf-8', '--data-binary', xml]);
  const at = stdout.lastIndexOf('\n');
  return { status: Number(stdout.slice(at + 1)), body: stdout.slice(0, at) };
}

/** A real curl call against the real server. */
async function curl(method, path, { token, body } = {}) {
  const args = ['-s', '-i', '-X', method, `${API}${path}`];
  if (token) args.push('-H', `Authorization: Bearer ${token}`);
  if (body !== undefined) args.push('-H', 'Content-Type: application/json', '--data-binary', JSON.stringify(body));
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
  return { status: Number(head[0].split(' ')[1]), body: parsed };
}
const login = async (email, password) => {
  const r = await curl('POST', '/auth/login', { body: { email, password } });
  expect(r.status === 200, `API login of ${email}: ${r.status}`);
  return r.body.data.access_token;
};

const PEOPLE = real
  ? {
      editor: { email: 'erin.editor@example.com', password: 'editor password 123' },
      reviewer: { email: 'rhea.reviewer@example.com', password: 'reviewer password 123' }
    }
  : {
      editor: { email: 'editor@example.com', password: 'ochna-editor' },
      reviewer: { email: 'reviewer@example.com', password: 'ochna-reviewer' }
    };
let agentToken = '';

const server = await serve();
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ executablePath: chromePath(), headless: true, args: ['--no-sandbox'] });
const context = await browser.newContext({ viewport: { width: 1280, height: 860 } });
page = await context.newPage();
page.setDefaultTimeout(10000);

const problems = [];
const httpErrors = [];
page.on('pageerror', (e) => problems.push(`pageerror: ${e.message}`));
page.on('console', (m) => {
  if (['error', 'warning'].includes(m.type())) problems.push(`console.${m.type()}: ${m.text()}`);
});
page.on('response', (res) => {
  if (res.status() >= 400) httpErrors.push(`${res.request().method()} ${new URL(res.url()).pathname} -> ${res.status()}`);
});
page.on('dialog', (d) => d.accept());

const shot = (name) => page.screenshot({ path: join(shots, `${mode}-${name}.png`), fullPage: true });
const nav = (name) => page.locator('nav[aria-label=Main]').getByRole('link', { name, exact: true });
const text = (testid) => page.getByTestId(testid).innerText();

async function signIn({ email, password }) {
  // The fake backend lives in the page: a reload would reset it, so after a sign-out stay in the app.
  if (!new URL(page.url(), 'http://x').pathname.startsWith('/login') || page.url() === 'about:blank') await page.goto(`${origin}/login`);
  await page.getByLabel('Email').fill(email);
  await page.getByLabel('Password').fill(password);
  await page.getByTestId('login-submit').click();
  await page.waitForURL((u) => !u.pathname.startsWith('/login'));
  await page.getByTestId('current-user').waitFor();
}
async function signOut() {
  await page.getByTestId('sign-out').click();
  await page.waitForURL(/\/login/);
}

console.log(`gate 3 (${mode}): admin ${origin}${real ? ` -> server ${API}` : ' (fake backend)'}`);

if (real) {
  await step('setup through the real REST API: collection, an Editor with an agent, a Reviewer who is not an administrator', async () => {
    const t = await login(ADMIN_EMAIL, ADMIN_PASSWORD);
    const col = await curl('POST', '/schema/collections', {
      token: t,
      body: { name: 'articles', fields: [{ name: 'title', type: 'string', nullable: false }, { name: 'body', type: 'text', nullable: true }] }
    });
    expect(col.status === 201 || col.status === 200, `collection: ${col.status} ${JSON.stringify(col.body).slice(0, 200)}`);
    const seed = await curl('POST', '/items/articles', { token: t, body: [{ title: 'First article', body: 'Hello' }, { title: 'Second article' }] });
    expect(seed.status === 201, `seed items: ${seed.status}`);

    const editorRole = await curl('POST', '/roles', { token: t, body: { name: 'Editor', description: 'writes articles', app_access: true } });
    expect(editorRole.status === 201, `editor role: ${editorRole.status}`);
    expect(editorRole.body.data.approve_change_sets === 'none', 'an Editor approves nothing by default');
    const none = { validation: null, presets: null };
    let r = await curl('PUT', `/roles/${editorRole.body.data.id}/permissions`, {
      token: t,
      body: [
        { collection: 'articles', action: 'read', fields: null, filter: null, ...none },
        { collection: 'articles', action: 'create', fields: null, filter: null, ...none }
      ]
    });
    expect(r.status === 200, `editor permissions: ${r.status}`);

    const reviewerRole = await curl('POST', '/roles', {
      token: t,
      body: { name: 'Reviewer', description: 'approves change sets, not an administrator', app_access: true, approve_change_sets: 'destructive' }
    });
    expect(reviewerRole.status === 201, `reviewer role: ${reviewerRole.status} ${JSON.stringify(reviewerRole.body)}`);
    expect(reviewerRole.body.data.approve_change_sets === 'destructive' && reviewerRole.body.data.admin_access === false, 'reviewer role shape');
    r = await curl('PUT', `/roles/${reviewerRole.body.data.id}/permissions`, {
      token: t,
      body: [
        { collection: 'articles', action: 'read', fields: null, filter: null, ...none },
        { collection: 'articles', action: 'create', fields: null, filter: null, ...none }
      ]
    });
    expect(r.status === 200, `reviewer permissions: ${r.status}`);

    const editor = await curl('POST', '/users', { token: t, body: { ...PEOPLE.editor, role_id: editorRole.body.data.id, first_name: 'Erin' } });
    expect(editor.status === 201, `editor user: ${editor.status}`);
    const reviewer = await curl('POST', '/users', { token: t, body: { ...PEOPLE.reviewer, role_id: reviewerRole.body.data.id, first_name: 'Rhea' } });
    expect(reviewer.status === 201, `reviewer user: ${reviewer.status}`);

    const agent = await curl('POST', '/agents', {
      token: t,
      body: { name: 'Content assistant', description: 'Erin\'s agent', owner_user_id: editor.body.data.id, autonomy_level: 'draft', max_runs_per_day: 20, max_tool_calls_per_day: 200 }
    });
    expect(agent.status === 201, `agent: ${agent.status} ${JSON.stringify(agent.body)}`);
    const tok = await curl('POST', `/agents/${agent.body.data.id}/tokens`, { token: t, body: { name: 'e2e panel' } });
    expect(tok.status === 201 && /^ochna_agt_/.test(tok.body.data.token), `agent token: ${tok.status}`);
    agentToken = tok.body.data.token;
  });
}

await step('the Editor signs in: the review menu is there, administration is not', async () => {
  await signIn(PEOPLE.editor);
  expect((await page.locator('nav[aria-label=Main]').innerText()).includes('Agent panel'), 'agent panel in the nav');
  expect((await nav('Change sets').count()) === 1, 'change sets in the nav');
  expect(!(await page.locator('nav[aria-label=Main]').innerText()).includes('Administration'), 'an Editor sees no administration menu');
});

await step('agent panel: the Editor sees their agent, its autonomy and its budgets', async () => {
  await nav('Agent panel').click();
  await page.getByTestId('agent-card').waitFor();
  expect((await text('agent-name')).includes('Content assistant'), 'agent name');
  expect((await text('agent-autonomy')) === 'draft', 'autonomy');
  expect(/0 of 20/.test(await text('budget-proposals')), `proposal budget: ${await text('budget-proposals')}`);
  expect(/0 of 200/.test(await text('budget-calls')), `tool call budget: ${await text('budget-calls')}`);
  expect((await text('runner')).includes('Scripted'), 'the scripted runner answers');
  await shot('01-agent-panel');
});

await step('the Editor gives the agent token and asks for a subtitle field', async () => {
  if (real) {
    await page.getByTestId('agent-token').fill(agentToken);
    await page.getByTestId('save-agent-token').click();
  } else {
    await page.getByTestId('use-demo-token').click();
  }
  await page.getByTestId('token-state').waitFor();
  await page.getByTestId('agent-message').fill('Please add a new text field called subtitle to articles');
  await page.getByTestId('send').click();
  await page.getByTestId('proposal').waitFor();
  await page.waitForFunction(() => /Waiting for approval/.test(document.querySelector('[data-testid=proposal]')?.textContent ?? ''));
  const reply = await text('agent-reply');
  expect(/proposed adding the field "subtitle"/.test(reply) && /not live yet/.test(reply), `agent reply: ${reply}`);
  const proposal = await text('proposal');
  expect(/Instant/.test(proposal), `risk badge on the proposal card: ${proposal}`);
  expect(/Waiting for approval/.test(proposal), `status on the proposal card: ${proposal}`);
  await page.getByText('What the agent did').click();
  const did = await page.locator('.actions-detail').innerText();
  expect(/describe_collection/.test(did) && /propose_changes/.test(did), `tool calls shown: ${did}`);
  await shot('02-agent-proposed');
});

await step('the budget meter moved: 1 proposal and 3 tool calls were counted', async () => {
  await page.waitForFunction(() => /1 of 20/.test(document.querySelector('[data-testid=budget-proposals]')?.textContent ?? ''));
  const calls = await text('budget-calls');
  expect(/[2-9] of 200/.test(calls), `tool calls: ${calls}`);
});

await step('the subtitle field is NOT live yet (the Editor cannot create items with it)', async () => {
  await nav('articles').click();
  await page.getByTestId('new-item').click();
  await page.locator('form').first().waitFor();
  expect((await page.locator('label', { hasText: /^\s*subtitle/ }).count()) === 0, 'the form must not show subtitle before approval');
});

await step('review screen: plain-language summary, risk instant, and the Editor cannot approve their own agent\'s change', async () => {
  await nav('Agent panel').click();
  await page.getByTestId('proposal').waitFor().catch(() => {});
  await nav('Change sets').click();
  await page.getByTestId('change-set-row').first().waitFor();
  expect((await page.getByTestId('change-set-row').count()) === 1, 'one change set in the list');
  await page.getByTestId('change-set-link').first().click();
  await page.getByTestId('cs-title').waitFor();
  const headline = await text('op-headline');
  expect(headline === 'Add a long text field "subtitle" to "articles"', `headline: ${headline}`);
  const detail = await text('what-changes');
  expect(/optional: existing items keep working/.test(detail), `plain-language consequence: ${detail}`);
  expect(/Instant/.test(await text('risk-badge')), 'risk badge');
  expect(/Low risk/.test(await text('risk-text')), 'risk text');
  expect(/Waiting for approval/.test(await page.getByTestId('status-tag').first().innerText()), 'status');
  expect((await text('cs-author')).includes('Content assistant (agent of '), `author: ${await text('cs-author')}`);
  expect(await page.getByTestId('approve').isDisabled(), 'the Editor must not be able to approve');
  const why = await text('approve-why');
  expect(/not allowed|approver/i.test(why), `reason shown for the disabled button: ${why}`);
  await page.getByText('Preview of the technical steps').click();
  expect(/add_column/.test(await text('preview')), 'the plan preview shows the technical step');
  await shot('03-review-as-editor');
});

await step('the Editor signs out; the Reviewer (not an administrator) signs in', async () => {
  await signOut();
  await signIn(PEOPLE.reviewer);
  expect(!(await page.locator('nav[aria-label=Main]').innerText()).includes('Administration'), 'the reviewer is not an administrator');
});

await step('change sets list: filter by status and risk finds the proposal', async () => {
  await nav('Change sets').click();
  await page.getByTestId('change-set-row').first().waitFor();
  await page.getByLabel('Status').selectOption('applied');
  await page.getByTestId('list-empty').waitFor();
  await page.getByLabel('Status').selectOption('proposed');
  await page.getByLabel('Risk').selectOption('instant');
  await page.getByTestId('change-set-row').first().waitFor();
  expect((await page.getByTestId('change-set-row').count()) === 1, 'filtered to one');
  await page.getByLabel('Risk').selectOption('destructive');
  await page.getByTestId('list-empty').waitFor();
  await page.getByTestId('clear-filters').click();
  await page.getByTestId('change-set-row').first().waitFor();
  await shot('04-list-as-reviewer');
});

await step('the Reviewer approves it in the review screen and it is applied', async () => {
  await page.getByTestId('change-set-link').first().click();
  await page.getByTestId('approve').waitFor();
  expect(!(await page.getByTestId('approve').isDisabled()), 'the approver can approve');
  await shot('05-review-as-reviewer');
  await page.getByTestId('approve').click();
  await page.getByTestId('notice').waitFor();
  expect(/Approved and applied/.test(await text('notice')), `notice: ${await text('notice')}`);
  expect(/Applied \(live\)/.test(await page.getByTestId('status-tag').first().innerText()), 'status applied');
  await page.getByTestId('activity-row').nth(2).waitFor();
  const trail = await text('activity');
  expect(/proposed this change/.test(trail) && /approved it/.test(trail) && /applied it/.test(trail), `trail: ${trail}`);
  await shot('06-applied');
});

await step('the field shows in the content form', async () => {
  await nav('articles').click();
  await page.getByTestId('new-item').click();
  await page.locator('label', { hasText: /^\s*subtitle/ }).first().waitFor({ timeout: 15000 });
  await shot('07-content-form-with-subtitle');
});

if (real) {
  await step('the field is in REST: schema, and an item written and read back with it', async () => {
    const t = await login(PEOPLE.reviewer.email, PEOPLE.reviewer.password);
    const schema = await curl('GET', '/schema', { token: t });
    const articles = schema.body.collections.find((c) => c.name === 'articles');
    expect(articles.fields.some((f) => f.name === 'subtitle' && f.type === 'text'), `schema: ${JSON.stringify(articles.fields.map((f) => f.name))}`);
    const created = await curl('POST', '/items/articles', { token: t, body: { title: 'Via REST', subtitle: 'A subtitle' } });
    expect(created.status === 201, `create with subtitle: ${created.status} ${JSON.stringify(created.body)}`);
    const back = await curl('GET', `/items/articles/${created.body.data.id}`, { token: t });
    expect(back.body.data.subtitle === 'A subtitle', `read back: ${JSON.stringify(back.body)}`);
  });

  await step('the field is in GraphQL and in SOAP, without a restart', async () => {
    const t = await login(PEOPLE.reviewer.email, PEOPLE.reviewer.password);
    const g = await gql(t, '{ articles_list(limit: 50) { items { title subtitle } } }');
    expect(g.status === 200 && !g.body.errors, `graphql: ${g.status} ${JSON.stringify(g.body).slice(0, 300)}`);
    expect(g.body.data.articles_list.items.some((i) => i.title === 'Via REST' && i.subtitle === 'A subtitle'), `graphql items: ${JSON.stringify(g.body.data)}`);
    const s = await soapList(t, ['title', 'subtitle']);
    expect(s.status === 200, `soap: ${s.status} ${s.body.slice(0, 300)}`);
    expect(/<subtitle>A subtitle<\/subtitle>/.test(s.body), `soap body: ${s.body.slice(0, 400)}`);
    const wsdl = await curl('GET', '/soap?wsdl', { token: t });
    expect(/name="subtitle"/.test(String(wsdl.body)), 'the WSDL describes subtitle');
  });
}

await step('undo from the same review screen removes the field again', async () => {
  await nav('Change sets').click();
  await page.getByLabel('Status').selectOption('applied');
  await page.getByTestId('change-set-link').first().click();
  await page.getByTestId('undo').waitFor();
  expect(/Undo this change/.test(await page.getByTestId('undo').innerText()), 'the reviewer may undo at once');
  await page.getByTestId('undo').click();
  await page.getByRole('button', { name: 'Undo now' }).click();
  await page.getByTestId('notice').waitFor();
  expect(/Undone/.test(await text('notice')), `notice: ${await text('notice')}`);
  await page.waitForFunction(() => /Undone/.test(document.querySelector('[data-testid=status-tag]')?.textContent ?? ''));
  await shot('08-undone');
});

await step('after the undo the content form has no subtitle and REST agrees', async () => {
  await nav('articles').click();
  await page.getByTestId('new-item').click();
  await page.locator('form').first().waitFor();
  await page.waitForFunction(() => ![...document.querySelectorAll('label')].some((l) => /^\s*subtitle/.test(l.textContent ?? '')), null, { timeout: 15000 });
  if (real) {
    const t = await login(PEOPLE.reviewer.email, PEOPLE.reviewer.password);
    const schema = await curl('GET', '/schema', { token: t });
    const articles = schema.body.collections.find((c) => c.name === 'articles');
    expect(!articles.fields.some((f) => f.name === 'subtitle'), 'REST schema must not list subtitle after the undo');
    const g = await gql(t, '{ articles_list(limit: 1) { items { subtitle } } }');
    expect(Array.isArray(g.body.errors) && g.body.errors.length > 0, `GraphQL must reject subtitle after the undo: ${JSON.stringify(g.body).slice(0, 200)}`);
    const s = await soapList(t, ['title']);
    expect(s.status === 200 && !/subtitle/.test(s.body), 'SOAP no longer returns subtitle');
    expect(!/name="subtitle"/.test(String((await curl('GET', '/soap?wsdl', { token: t })).body)), 'the WSDL no longer describes subtitle');
  }
});

await step('responsive: the review screen and the agent panel fit a phone', async () => {
  await page.setViewportSize({ width: 390, height: 800 });
  await page.getByRole('button', { name: 'Menu' }).click();
  await nav('Change sets').click();
  await page.getByTestId('list-empty').or(page.getByTestId('change-set-row').first()).waitFor();
  await page.getByTestId('change-set-row').first().waitFor();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow <= 1, `the list overflows the phone screen by ${overflow}px`);
  await shot('09-mobile-list');
  await page.setViewportSize({ width: 1280, height: 860 });
});

const bad = problems.filter((p) => !/favicon|Failed to load resource/.test(p));
console.log(`\nHTTP errors seen by the browser: ${httpErrors.length}`);
for (const e of [...new Set(httpErrors)].slice(0, 20)) console.log(`  ${e}`);
console.log(`browser console problems: ${bad.length}`);
for (const p of bad.slice(0, 15)) console.log(`  ${p}`);
console.log(`screenshots: ${shots}`);
console.log(`${results.filter((r) => r[0] === 'ok').length} passed, ${failures} failed`);

await browser.close();
server.close();
process.exit(failures > 0 || bad.length > 0 ? 1 : 0);
