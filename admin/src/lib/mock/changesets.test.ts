import { beforeEach, describe, expect, it } from 'vitest';
import { createClient, type OchnaClient } from '../api/client';
import { ApiError } from '../api/errors';
import { TokenStore } from '../api/tokens';
import { McpClient } from '../agent/mcp';
import { ScriptedAgentRunner } from '../agent/runner';
import { MOCK_AGENT, MOCK_CREDENTIALS, fakeBackendFetch, mockState, resetMockBackend } from './backend';

const URL = 'http://mock.test';
const mk = (): OchnaClient => createClient({ baseUrl: URL, fetch: fakeBackendFetch, tokens: new TokenStore(null) });
const agentMcp = (token: string = MOCK_AGENT.token) => new McpClient({ url: `${URL}/mcp`, token, fetch: fakeBackendFetch });

let admin: OchnaClient;
let editor: OchnaClient;
let reviewer: OchnaClient;

beforeEach(async () => {
  resetMockBackend({ latencyMs: 0, demoAgent: true });
  admin = mk();
  editor = mk();
  reviewer = mk();
  await admin.login(MOCK_CREDENTIALS.admin.email, MOCK_CREDENTIALS.admin.password);
  await editor.login(MOCK_CREDENTIALS.editor.email, MOCK_CREDENTIALS.editor.password);
  await reviewer.login(MOCK_CREDENTIALS.reviewer.email, MOCK_CREDENTIALS.reviewer.password);
});

const code = async (p: Promise<unknown>) => {
  const e = await p.catch((x: unknown) => x);
  expect(e).toBeInstanceOf(ApiError);
  return `${(e as ApiError).status} ${(e as ApiError).code}`;
};

const ASK = 'Please add a new text field called subtitle to articles';

describe('who may approve', () => {
  it('shows the approval level in /users/me', async () => {
    expect((await admin.me()).approve_change_sets).toBe('destructive');
    expect((await reviewer.me()).approve_change_sets).toBe('destructive');
    expect((await editor.me()).approve_change_sets).toBe('none');
  });

  it('the reviewer role carries the level and an admin can change it', async () => {
    const roles = await admin.listRoles();
    const r = roles.find((x) => x.name === 'Reviewer')!;
    expect(r.approve_change_sets).toBe('destructive');
    expect((await admin.updateRole(r.id, { approve_change_sets: 'instant' })).approve_change_sets).toBe('instant');
    expect(await code(admin.updateRole(r.id, { approve_change_sets: 'everything' as never }))).toBe('422 validation_error');
  });
});

describe('the scripted agent proposes through /mcp', () => {
  it('proposes the field and leaves it waiting for a reviewer', async () => {
    const reply = await new ScriptedAgentRunner().run(ASK, { mcp: agentMcp() });
    expect(reply.error).toBeUndefined();
    expect(reply.changeSet).toMatchObject({ status: 'proposed', risk: 'instant', applied: false });
    expect(reply.actions.map((a) => a.tool)).toEqual(['describe_collection', 'propose_changes']);
    // not live yet
    const schema = await editor.getSchema();
    expect(schema.collections.find((c) => c.name === 'articles')?.fields.some((f) => f.name === 'subtitle')).toBe(false);
  });

  it('refuses a token that is not an agent token', async () => {
    await expect(new ScriptedAgentRunner().run(ASK, { mcp: agentMcp('ochna_agt_nonsense00000000') })).rejects.toThrow(/refused/);
  });

  it('answers a request it does not understand without calling anything', async () => {
    const reply = await new ScriptedAgentRunner().run('make me a sandwich', { mcp: agentMcp() });
    expect(reply.actions).toEqual([]);
    expect(reply.changeSet).toBeUndefined();
  });
});

describe('review: approve, content form, undo', () => {
  async function propose() {
    const reply = await new ScriptedAgentRunner().run(ASK, { mcp: agentMcp() });
    return reply.changeSet!.id;
  }

  it('the editor sees the set but cannot approve it; the reviewer can', async () => {
    const id = await propose();
    const asEditor = await editor.getChangeSet(id);
    expect(asEditor.abilities?.approve).toMatchObject({ allowed: false, code: 'forbidden' });
    expect(asEditor.author_name).toBe(MOCK_AGENT.name);
    expect(asEditor.on_behalf_of_name).toBe(MOCK_CREDENTIALS.editor.email);
    expect(await code(editor.approveChangeSet(id))).toBe('403 forbidden');
    const asReviewer = await reviewer.getChangeSet(id);
    expect(asReviewer.abilities?.approve.allowed).toBe(true);
    expect(asReviewer.plan?.ops[0].steps?.[0].kind).toBe('add_column');
  });

  it('a reviewer approves it, the field is live, and undo removes it', async () => {
    const id = await propose();
    const applied = await reviewer.approveChangeSet(id);
    expect(applied.status).toBe('applied');
    expect(applied.decided_by_name).toBe(MOCK_CREDENTIALS.reviewer.email);
    const fields = (await editor.getSchema()).collections.find((c) => c.name === 'articles')!.fields;
    expect(fields.some((f) => f.name === 'subtitle')).toBe(true);

    expect((await reviewer.getChangeSet(id)).abilities?.undo).toEqual({ allowed: true });
    const undone = await reviewer.undoChangeSet(id);
    expect(undone.applied).toBe(true);
    expect((await editor.getSchema()).collections.find((c) => c.name === 'articles')!.fields.some((f) => f.name === 'subtitle')).toBe(false);
    expect((await reviewer.getChangeSet(id)).status).toBe('undone');
    const trail = (await reviewer.getChangeSetActivity(id)).map((a) => a.action);
    expect(trail).toEqual(expect.arrayContaining(['change_set.propose', 'change_set.approve', 'change_set.apply', 'change_set.undo']));
  });

  it('separation of duties: a designated approver cannot approve what their own agent proposed', async () => {
    // make the Editor's agent belong to the reviewer
    const agent = mockState().agents[0];
    await admin.updateAgent(agent.id, { owner_user_id: mockState().users.find((u) => u.email === MOCK_CREDENTIALS.reviewer.email)!.id });
    const id = await propose();
    const view = await reviewer.getChangeSet(id);
    expect(view.abilities?.approve).toMatchObject({ allowed: false, code: 'separation_of_duties' });
    expect(await code(reviewer.approveChangeSet(id))).toBe('403 separation_of_duties');
    expect((await admin.approveChangeSet(id)).status).toBe('applied');
  });

  it('a low approval level cannot approve a destructive set', async () => {
    const r = (await admin.listRoles()).find((x) => x.name === 'Reviewer')!;
    await admin.updateRole(r.id, { approve_change_sets: 'instant' });
    const id = await propose();
    expect((await reviewer.approveChangeSet(id)).status).toBe('applied');
    // the undo of an added field drops a column: destructive, beyond 'instant'
    expect((await reviewer.getChangeSet(id)).abilities?.undo_applies_now).toBe(false);
    const undo = await reviewer.undoChangeSet(id);
    expect(undo.applied).toBe(false);
    expect(undo.change_set.status).toBe('proposed');
    expect(undo.change_set.risk).toBe('destructive');
    expect(await code(reviewer.approveChangeSet(undo.change_set.id))).toBe('403 approval_level_too_low');
    expect((await admin.approveChangeSet(undo.change_set.id)).status).toBe('applied');
  });

  it('reject keeps the schema as it was and filters find the set', async () => {
    const id = await propose();
    const rejected = await reviewer.rejectChangeSet(id, 'not now');
    expect(rejected.status).toBe('rejected');
    expect(await code(reviewer.approveChangeSet(id))).toBe('409 invalid_state');
    expect((await reviewer.listChangeSets({ status: 'rejected' })).map((s) => s.id)).toEqual([id]);
    expect(await reviewer.listChangeSets({ status: 'applied' })).toEqual([]);
    expect(await reviewer.listChangeSets({ risk: 'instant' })).toHaveLength(1);
    expect(await reviewer.listChangeSets({ agent: mockState().agents[0].id })).toHaveLength(1);
    expect(await code(reviewer.listChangeSets({ risk: 'huge' as never }))).toBe('400 invalid_request');
  });

  it('a person without a role of their own sees nothing of others', async () => {
    const id = await propose();
    await admin.createUser({ email: 'nobody@example.com', password: 'longenough' });
    const nobody = mk();
    await nobody.login('nobody@example.com', 'longenough');
    expect(await code(nobody.getChangeSet(id))).toBe('404 not_found');
  });
});

describe('agent budgets', () => {
  it('the proposal budget refuses with 429 and counts in usage', async () => {
    const agent = mockState().agents[0];
    await admin.updateAgent(agent.id, { max_runs_per_day: 1 });
    const mcp = agentMcp();
    const first = await new ScriptedAgentRunner().run(ASK, { mcp });
    expect(first.changeSet).toBeDefined();
    const second = await new ScriptedAgentRunner().run('add a text field called teaser to articles', { mcp });
    expect(second.error).toMatchObject({ code: 'agent_budget_exceeded', status: 429 });
    expect(second.changeSet).toBeUndefined();
    const mine = (await editor.listMyAgents())[0];
    expect(mine.usage).toMatchObject({ proposals: 1, proposals_denied: 1 });
    expect(mine.max_runs_per_day).toBe(1);
  });

  it('the tool call budget stops every tool, and the denial is logged once', async () => {
    const agent = mockState().agents[0];
    await admin.updateAgent(agent.id, { max_tool_calls_per_day: 2 });
    const mcp = agentMcp();
    expect((await mcp.callTool('describe_collection', { collection: 'articles' })).ok).toBe(true);
    expect((await mcp.callTool('list_change_sets')).ok).toBe(true);
    const denied = await mcp.callTool('list_change_sets');
    expect(denied).toMatchObject({ ok: false, error: { code: 'agent_budget_exceeded', status: 429 } });
    await mcp.callTool('list_change_sets');
    expect(mockState().engine.activity.filter((a) => a.action === 'agent.budget_exceeded')).toHaveLength(1);
  });

  it('only the owner sees their agents in /agents/mine', async () => {
    expect((await editor.listMyAgents()).map((a) => a.name)).toEqual([MOCK_AGENT.name]);
    expect(await reviewer.listMyAgents()).toEqual([]);
  });
});
