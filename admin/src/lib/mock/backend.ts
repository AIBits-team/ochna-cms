/**
 * In-memory fake of the Ochna backend (docs/api-phase0.md + docs/api-phase1.md), exposed as a
 * fetch-compatible function so the real API client runs unchanged against it.
 *
 * It implements the contract, not the storage: authentication (login, refresh rotation and
 * reuse detection, logout, API tokens, a login throttle), the permission engine for items
 * (field allow-lists, row filters, presets, validation), the filter language, roles, users,
 * and the schema endpoints with migration plans. State lives in memory and resets on reload.
 *
 * Dev conveniences (documented in the README):
 *  - collection names starting with `demo_rewrite_` / `demo_destructive_` get an extra
 *    rewrite / destructive plan step
 *  - `simulateRemoteChange()` bumps the schema version; `expireAccessTokens()` makes every
 *    access token expire so the refresh path can be tried
 */
import {
  APPROVAL_LEVELS,
  AUTONOMY_LEVELS,
  PERMISSION_ACTIONS,
  isWorkflowField,
  type Agent,
  type AgentToken,
  type ApprovalLevel,
  type ApiToken,
  type Collection,
  type Field,
  type Item,
  type Permission,
  type PermissionAction
} from '../api/types';
import {
  QueryError,
  checkFilter,
  filterFieldNames,
  matchesAst,
  parseFilter,
  resolveDeep,
  sortItems,
  type Ast,
  type EvalContext,
  type TypeMap
} from './query';
import {
  COLLECTION_IDENT,
  annotation,
  normaliseField,
  planAddField,
  planCreate,
  planDropCollection,
  planDropField,
  planPatchField,
  planWorkflow,
  statusIndex,
  workflowFields,
  validateField,
  worstClass,
  type MockOperation
} from './schema';
import { ChangeSetEngine, EngineError, type Caller } from './changesets';
import { MOCK_AGENT, MOCK_CREDENTIALS, buildSeed, type MockAccount, type MockRole } from './seed';

export { MOCK_AGENT, MOCK_CREDENTIALS };

/* -------------------------------------------------------------------- state */

interface Session {
  id: string;
  userId: string;
  revoked: boolean;
}

interface AccessToken {
  userId: string;
  sessionId: string;
  expires: number;
}

interface StoredToken extends ApiToken {
  secret: string;
}

interface StoredAgentToken extends AgentToken {
  secret: string;
}

interface MockState {
  version: number;
  nodeId: string;
  collections: Collection[];
  items: Record<string, Item[]>;
  roles: MockRole[];
  permissions: Record<string, Permission[]>;
  users: MockAccount[];
  tokens: StoredToken[];
  agents: Agent[];
  agentTokens: StoredAgentToken[];
  engine: ChangeSetEngine;
  sessions: Map<string, Session>;
  access: Map<string, AccessToken>;
  /** refresh token -> session; `used` ones trigger reuse detection. */
  refresh: Map<string, { sessionId: string; used: boolean; expires: number }>;
  failures: Map<string, number[]>;
  lockedUntil: Map<string, number>;
}

export interface MockOptions {
  /** Artificial latency per request in ms (default 60; tests use 0). */
  latencyMs?: number;
  /** Failed logins per email before the throttle answers 429 (default 5). */
  maxLoginFailures?: number;
  /** How long the throttle lasts, in ms (default 15 000). */
  lockoutMs?: number;
  /** Access token lifetime in ms (default 15 minutes, like the server). */
  accessTtlMs?: number;
  /** Start without demo items. */
  noItems?: boolean;
  /** Seed the editor's demo agent and its fixed token (on in the app, off by default in tests). */
  demoAgent?: boolean;
}

const config = { latencyMs: 60, maxLoginFailures: 5, lockoutMs: 15_000, accessTtlMs: 15 * 60_000 };
const REFRESH_TTL_MS = 30 * 24 * 3_600_000;

let counter = 0;

function uuid(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') return crypto.randomUUID();
  counter += 1;
  const hex = (n: number, w: number) => n.toString(16).padStart(w, '0');
  return `${hex(Date.now() % 0xffffffff, 8)}-${hex(counter, 4)}-4000-8000-${hex(Math.floor(Math.random() * 0xffffffffffff), 12)}`;
}

function randomToken(len = 24): string {
  const chars = 'abcdefghijklmnopqrstuvwxyz0123456789';
  let out = '';
  for (let i = 0; i < len; i++) out += chars[Math.floor(Math.random() * chars.length)];
  return out;
}

const nowIso = () => new Date().toISOString();

function freshState(opts: MockOptions = {}): MockState {
  const seed = buildSeed({ items: !opts.noItems, demoAgent: opts.demoAgent });
  const created = '2026-01-01T09:00:00.000Z';
  const next: MockState = {
    version: 1,
    nodeId: 'mock-node-1',
    collections: seed.collections,
    items: seed.items,
    roles: seed.roles,
    permissions: seed.permissions,
    users: seed.users,
    tokens: [],
    agents: seed.agents,
    agentTokens: seed.agentTokens.map((t, i) => ({
      id: `00000000-0000-4000-8000-0000000000d${i}`,
      agent_id: t.agent_id,
      name: 'demo',
      prefix: t.secret.slice(10, 18),
      created_at: created,
      expires_at: null,
      last_used_at: null,
      revoked_at: null,
      secret: t.secret
    })),
    engine: undefined as unknown as ChangeSetEngine,
    sessions: new Map(),
    access: new Map(),
    refresh: new Map(),
    failures: new Map(),
    lockedUntil: new Map()
  };
  next.engine = new ChangeSetEngine({
    collections: () => next.collections,
    items: () => next.items,
    users: () => next.users,
    roles: () => next.roles,
    agents: () => next.agents,
    schemaChanged: () => ++next.version,
    uuid,
    nowIso
  });
  next.engine.permissionsOf = (roleId) => next.permissions[roleId] ?? [];
  return next;
}

let state: MockState = freshState({ demoAgent: true });

export function resetMockBackend(opts: MockOptions = {}): void {
  config.latencyMs = opts.latencyMs ?? 60;
  config.maxLoginFailures = opts.maxLoginFailures ?? 5;
  config.lockoutMs = opts.lockoutMs ?? 15_000;
  config.accessTtlMs = opts.accessTtlMs ?? 15 * 60_000;
  state = freshState(opts);
}

/** Simulates another node/user changing the schema: bumps the version. */
export function simulateRemoteChange(): number {
  state.version += 1;
  return state.version;
}

/** Makes every issued access token expire, so the next request must refresh. */
export function expireAccessTokens(): void {
  for (const t of state.access.values()) t.expires = Date.now() - 1;
}

/** Test/debug peek into the fake database. */
export function mockState(): Readonly<MockState> {
  return state;
}

/* ------------------------------------------------------------------- plumbing */

class HttpError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly details?: unknown,
    readonly headers: Record<string, string> = {}
  ) {
    super(message);
  }
}

const json = (status: number, body: unknown, headers: Record<string, string> = {}): Response =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json', ...headers } });

const data = (status: number, d: unknown, meta?: unknown) => json(status, meta ? { data: d, meta } : { data: d });
const noContent = () => new Response(null, { status: 204 });

function errorBody(code: string, message: string, details?: unknown) {
  return { error: details === undefined ? { code, message } : { code, message, details } };
}

const fail = (status: number, code: string, message: string, details?: unknown): never => {
  throw new HttpError(status, code, message, details);
};

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const SYSTEM_FIELDS = ['id', 'created_at', 'updated_at'];

/* ------------------------------------------------------------------ principals */

type Principal =
  | { kind: 'anonymous' }
  | {
      kind: 'user';
      user: MockAccount;
      role: MockRole | null;
      admin: boolean;
      /** Set when the request came with an agent token. */
      agent?: Agent;
      credential: 'session' | 'api_token' | 'agent';
    };

function principalFor(user: MockAccount, credential: 'session' | 'api_token' = 'session'): Principal {
  const role = state.roles.find((r) => r.id === user.role_id) ?? null;
  return { kind: 'user', user, role, admin: role?.admin_access === true, credential };
}

/** The caller as the change set engine knows them. */
function callerOf(p: Principal): Caller {
  const u = requireUser(p);
  return { user: u.user, role: u.role, admin: u.admin, agent: u.agent, credential: u.credential };
}

function authenticate(headers: Headers): Principal {
  const auth = headers.get('authorization');
  if (auth === null) return { kind: 'anonymous' };
  const m = /^Bearer (\S+)$/.exec(auth);
  if (!m) return fail(401, 'token_invalid', 'invalid credentials');
  const token = m[1];

  if (token.startsWith('ochna_pat_')) {
    const t = state.tokens.find((x) => x.secret === token);
    if (!t || t.revoked_at) return fail(401, 'token_invalid', 'invalid token');
    if (t.expires_at && Date.parse(t.expires_at) <= Date.now()) return fail(401, 'token_expired', 'token expired');
    const user = state.users.find((u) => u.id === t.user_id);
    if (!user || user.status !== 'active') return fail(401, 'token_invalid', 'invalid token');
    t.last_used_at = nowIso();
    return principalFor(user, 'api_token');
  }

  if (token.startsWith('ochna_agt_')) {
    // Simplified: the mock acts as the owner (owner's role, no permission
    // intersection) and is admin only when owner and cap role are both admin.
    const t = state.agentTokens.find((x) => x.secret === token);
    if (!t || t.revoked_at) return fail(401, 'token_invalid', 'invalid token');
    if (t.expires_at && Date.parse(t.expires_at) <= Date.now()) return fail(401, 'token_expired', 'token expired');
    const agent = state.agents.find((x) => x.id === t.agent_id);
    const owner = agent && state.users.find((u) => u.id === agent.owner_user_id);
    if (!agent || !owner || owner.status !== 'active') return fail(401, 'token_invalid', 'invalid token');
    if (agent.status !== 'active') return fail(403, 'forbidden', 'the agent is paused');
    t.last_used_at = nowIso();
    const p = principalFor(owner);
    const cap = state.roles.find((r) => r.id === agent.cap_role_id);
    return p.kind === 'user' ? { ...p, admin: p.admin && cap?.admin_access === true, agent, credential: 'agent' } : p;
  }

  const a = state.access.get(token);
  if (!a) return fail(401, 'token_invalid', 'invalid token');
  if (a.expires <= Date.now()) return fail(401, 'token_expired', 'access token expired');
  const user = state.users.find((u) => u.id === a.userId);
  if (!user) return fail(401, 'token_invalid', 'invalid token');
  return principalFor(user);
}

function requireUser(p: Principal): Extract<Principal, { kind: 'user' }> {
  if (p.kind === 'anonymous') return fail(401, 'unauthenticated', 'authentication required');
  return p;
}

function requireAdmin(p: Principal): Extract<Principal, { kind: 'user' }> {
  const u = requireUser(p);
  if (!u.admin) return fail(403, 'forbidden', 'administrator access required');
  return u;
}

function evalContext(p: Principal): EvalContext {
  return p.kind === 'user' ? { userId: p.user.id, roleId: p.user.role_id } : { userId: null, roleId: null };
}

/* ------------------------------------------------------------------------ auth */

function issueTokens(user: MockAccount, sessionId?: string) {
  let session = sessionId ? state.sessions.get(sessionId) : undefined;
  if (!session) {
    session = { id: uuid(), userId: user.id, revoked: false };
    state.sessions.set(session.id, session);
  }
  const access = `mock.${randomToken(32)}`;
  const refresh = `ochna_rt_${randomToken(32)}`;
  state.access.set(access, { userId: user.id, sessionId: session.id, expires: Date.now() + config.accessTtlMs });
  state.refresh.set(refresh, { sessionId: session.id, used: false, expires: Date.now() + REFRESH_TTL_MS });
  return { access_token: access, refresh_token: refresh, expires_in: Math.round(config.accessTtlMs / 1000) };
}

function revokeSessionsOf(userId: string): void {
  for (const s of state.sessions.values()) if (s.userId === userId) s.revoked = true;
  for (const [tok, a] of state.access) if (a.userId === userId) state.access.delete(tok);
}

function bodyObject(body: unknown): Record<string, unknown> {
  if (!isObj(body)) return fail(400, 'invalid_request', 'request body must be a JSON object');
  return body;
}

function login(body: unknown): Response {
  const b = bodyObject(body);
  const email = typeof b.email === 'string' ? b.email.trim().toLowerCase() : '';
  const password = typeof b.password === 'string' ? b.password : '';
  if (!email || !password) return fail(422, 'validation_error', 'email and password are required');

  const now = Date.now();
  const lock = state.lockedUntil.get(email) ?? 0;
  if (lock > now) {
    const secs = Math.max(1, Math.ceil((lock - now) / 1000));
    throw new HttpError(429, 'too_many_attempts', 'too many failed attempts, try again later', { retry_after: secs }, { 'Retry-After': String(secs) });
  }

  const user = state.users.find((u) => u.email.toLowerCase() === email);
  if (!user || user.status !== 'active' || user.password === null || user.password !== password) {
    const recent = [...(state.failures.get(email) ?? []).filter((t) => now - t < 60_000), now];
    state.failures.set(email, recent);
    if (recent.length >= config.maxLoginFailures) {
      state.lockedUntil.set(email, now + config.lockoutMs);
      state.failures.delete(email);
    }
    return fail(401, 'invalid_credentials', 'invalid email or password');
  }
  state.failures.delete(email);
  user.last_login_at = nowIso();
  return data(200, issueTokens(user));
}

function refresh(body: unknown): Response {
  const b = bodyObject(body);
  const token = typeof b.refresh_token === 'string' ? b.refresh_token : '';
  const rec = state.refresh.get(token);
  if (!rec) return fail(401, 'token_invalid', 'invalid refresh token');
  const session = state.sessions.get(rec.sessionId);
  if (!session || session.revoked) return fail(401, 'token_invalid', 'session revoked');
  if (rec.used) {
    // Reuse of a rotated token: assume theft and end the whole session.
    session.revoked = true;
    return fail(401, 'token_invalid', 'refresh token already used; session revoked');
  }
  if (rec.expires <= Date.now()) return fail(401, 'token_expired', 'refresh token expired');
  const user = state.users.find((u) => u.id === session.userId);
  if (!user || user.status !== 'active') return fail(401, 'token_invalid', 'invalid refresh token');
  rec.used = true;
  return data(200, issueTokens(user, session.id));
}

function logout(body: unknown): Response {
  const b = bodyObject(body);
  const rec = typeof b.refresh_token === 'string' ? state.refresh.get(b.refresh_token) : undefined;
  const session = rec ? state.sessions.get(rec.sessionId) : undefined;
  if (session) session.revoked = true;
  return noContent();
}

function me(p: Principal): Response {
  const u = requireUser(p);
  return data(200, {
    id: u.user.id,
    email: u.user.email,
    first_name: u.user.first_name,
    last_name: u.user.last_name,
    role: u.role ? { id: u.role.id, name: u.role.name } : null,
    admin: u.admin,
    app_access: u.admin || u.role?.app_access === true,
    approve_change_sets: state.engine.approvalLevel(callerOf(p))
  });
}

/* ---------------------------------------------------------------------- schema */

const typesOf = (c: Collection): TypeMap => ({
  id: 'uuid',
  created_at: 'timestamp',
  updated_at: 'timestamp',
  ...Object.fromEntries(c.fields.map((f) => [f.name, f.type]))
});

function collectionOf(name: string): Collection {
  return state.collections.find((c) => c.name === name) ?? fail(404, 'unknown_collection', `unknown collection '${name}'`);
}

interface ChangeInput {
  ops: MockOperation[];
  dryRun: boolean;
  confirm: boolean;
  /** Applies the change; returns the resulting collection definition. */
  apply: () => Collection | null;
  /** Throws when the change cannot run (a migration_failed). */
  precheck?: () => void;
  status: number;
}

function change(input: ChangeInput): Response {
  const cls = input.ops.length ? worstClass(input.ops) : 'instant';
  const base = {
    node_id: state.nodeId,
    dry_run: input.dryRun,
    class: cls,
    operations: input.ops
  };
  if (input.dryRun) {
    return json(200, { ...base, applied: false, confirmation_required: false, version: state.version, collection: null });
  }
  if (input.ops.length === 0) {
    return json(200, { ...base, applied: false, confirmation_required: false, version: state.version, collection: null });
  }
  if (cls !== 'instant' && !input.confirm) {
    return json(409, {
      ...base,
      applied: false,
      confirmation_required: true,
      version: state.version,
      collection: null,
      error: { code: 'confirmation_required', message: `this change is ${cls}; confirm it to apply` }
    });
  }
  input.precheck?.();
  const collection = input.apply();
  state.version += 1;
  return json(input.status, { ...base, applied: true, confirmation_required: false, version: state.version, collection });
}

function handleSchema(method: string, path: string, query: URLSearchParams, body: unknown, p: Principal): Response | null {
  if (!path.startsWith('/schema')) return null;
  if (method === 'GET' && path === '/schema') {
    const u = requireUser(p);
    if (!u.admin && !u.role?.app_access) return fail(403, 'forbidden', 'no access to the admin app');
    return json(200, { version: state.version, node_id: state.nodeId, collections: state.collections });
  }
  requireAdmin(p);
  const dryRun = query.get('dry_run') === 'true';
  const b = isObj(body) ? body : {};
  const confirm = b.confirm === true || query.get('confirm') === 'true';
  const validation = (message: string) => fail(422, 'validation_error', message);

  if (method === 'POST' && path === '/schema/collections') {
    bodyObject(body);
    const name = String(b.name ?? '');
    if (!COLLECTION_IDENT.test(name) || name.startsWith('ochna_')) {
      return validation(`invalid collection name '${name}': must match [a-z][a-z0-9_]{0,60}`);
    }
    const raw = b.fields === undefined ? [] : b.fields;
    if (!Array.isArray(raw)) return validation('fields must be an array');
    const fields = (raw as Record<string, unknown>[]).map(normaliseField);
    const seen = new Set<string>();
    for (const f of fields) {
      const err = validateField(f) ?? (seen.has(f.name) ? `duplicate field name '${f.name}'` : null);
      if (err) return validation(err);
      seen.add(f.name);
    }
    if (state.collections.some((c) => c.name === name)) return fail(409, 'conflict', `collection '${name}' already exists`);
    const workflow = b.workflow ?? 'none';
    if (workflow !== 'none' && workflow !== 'draft_publish') return validation('Unknown workflow');
    if (workflow === 'draft_publish') {
      if (fields.some((f) => isWorkflowField(f.name))) return validation('A field already uses a workflow field name');
      fields.push(...workflowFields());
    }
    const ops = planCreate(name, fields);
    if (workflow === 'draft_publish') ops.push(statusIndex(name, 'instant'));
    return change({
      ops,
      dryRun,
      confirm,
      status: 201,
      apply: () => {
        const col: Collection = { id: uuid(), name, workflow, fields: fields.map((f) => ({ ...f, id: uuid() })) };
        const description = annotation(b.description);
        const hint = annotation(b.agent_hint);
        if (description) col.description = description;
        if (hint) col.agent_hint = hint;
        state.collections.push(col);
        state.collections.sort((a, c) => a.name.localeCompare(c.name));
        state.items[name] = [];
        return col;
      }
    });
  }

  const fieldsPath = /^\/schema\/collections\/([^/]+)\/fields$/.exec(path);
  if (method === 'POST' && fieldsPath) {
    const col = collectionOf(decodeURIComponent(fieldsPath[1]));
    bodyObject(body);
    const field = normaliseField(b);
    const err = validateField(field);
    if (err) return validation(err);
    if (col.fields.some((f) => f.name === field.name)) return fail(409, 'conflict', `field '${field.name}' already exists`);
    const rows = state.items[col.name]?.length ?? 0;
    return change({
      ops: planAddField(col.name, field),
      dryRun,
      confirm,
      status: 201,
      precheck: () => {
        if (!field.nullable && field.default === null && rows > 0) {
          throw new HttpError(409, 'migration_failed', `cannot add a NOT NULL column without default to a table with ${rows} rows`);
        }
      },
      apply: () => {
        col.fields.push({ ...field, id: uuid() });
        for (const item of state.items[col.name] ?? []) item[field.name] = field.default;
        return col;
      }
    });
  }

  const fieldPath = /^\/schema\/collections\/([^/]+)\/fields\/([^/]+)$/.exec(path);
  if (fieldPath && (method === 'PATCH' || method === 'DELETE')) {
    const col = collectionOf(decodeURIComponent(fieldPath[1]));
    const fname = decodeURIComponent(fieldPath[2]);
    if (col.workflow === 'draft_publish' && isWorkflowField(fname)) return validation('The workflow manages this field');
    const old = col.fields.find((f) => f.name === fname);
    if (!old) return fail(404, 'not_found', `unknown field '${fname}'`);
    if (method === 'DELETE') {
      return change({
        ops: planDropField(col.name, fname),
        dryRun,
        confirm,
        status: 200,
        apply: () => {
          col.fields = col.fields.filter((f) => f.name !== fname);
          for (const item of state.items[col.name] ?? []) delete item[fname];
          return col;
        }
      });
    }
    bodyObject(body);
    const next: Field = {
      ...old,
      name: typeof b.name === 'string' ? b.name : old.name,
      type: (b.type as Field['type'] | undefined) ?? old.type,
      nullable: typeof b.nullable === 'boolean' ? b.nullable : old.nullable,
      unique: typeof b.unique === 'boolean' ? b.unique : old.unique,
      default: 'default' in b ? (b.default ?? null) : old.default
    };
    const err = validateField(next);
    if (err) return validation(err);
    if (next.name !== old.name && col.fields.some((f) => f.name === next.name)) return validation(`duplicate field name '${next.name}'`);
    return change({
      ops: planPatchField(col.name, old, next),
      dryRun,
      confirm,
      status: 200,
      apply: () => {
        Object.assign(old, next);
        if (next.name !== fname) {
          for (const item of state.items[col.name] ?? []) {
            item[next.name] = item[fname];
            delete item[fname];
          }
        }
        return col;
      }
    });
  }

  const colPath = /^\/schema\/collections\/([^/]+)$/.exec(path);
  if (method === 'PATCH' && colPath) {
    const col = collectionOf(decodeURIComponent(colPath[1]));
    const workflow = b.workflow;
    if (workflow !== 'none' && workflow !== 'draft_publish') return validation('Unknown workflow');
    const enable = workflow === 'draft_publish';
    const changed = workflow !== (col.workflow ?? 'none');
    if (changed && enable && col.fields.some((f) => isWorkflowField(f.name))) {
      return validation('A field already uses a workflow field name');
    }
    return change({
      ops: changed ? planWorkflow(col.name, enable) : [],
      dryRun, confirm, status: 200,
      apply: () => {
        const managed = workflowFields();
        col.workflow = workflow;
        col.fields = enable ? [...col.fields, ...managed.map((f) => ({ ...f, id: uuid() }))] :
          col.fields.filter((f) => !isWorkflowField(f.name));
        for (const row of state.items[col.name] ?? []) {
          for (const f of managed) {
            if (enable) row[f.name] = f.name === 'status' ? 'published' : null;
            else delete row[f.name];
          }
        }
        return col;
      }
    });
  }
  if (method === 'DELETE' && colPath) {
    const col = collectionOf(decodeURIComponent(colPath[1]));
    return change({
      ops: planDropCollection(col.name),
      dryRun,
      confirm,
      status: 200,
      apply: () => {
        state.collections = state.collections.filter((c) => c !== col);
        delete state.items[col.name];
        return null;
      }
    });
  }
  return fail(404, 'not_found', `no route for ${method} ${path}`);
}

/* ----------------------------------------------------------------------- items */

type Scope = 'admin' | Permission;

function rolePermissions(p: Principal): Permission[] {
  const roleId = p.kind === 'user' ? (p.user.role_id ?? 'public') : 'public';
  return state.permissions[roleId] ?? [];
}

function scopeFor(p: Principal, collection: string, action: PermissionAction): Scope {
  if (p.kind === 'user' && p.admin) return 'admin';
  const perm = rolePermissions(p).find((x) => x.collection === collection && x.action === action);
  if (!perm) {
    return p.kind === 'anonymous'
      ? fail(401, 'unauthenticated', 'authentication required')
      : fail(403, 'forbidden', `no permission to ${action} '${collection}'`);
  }
  return perm;
}

const allowedFields = (scope: Scope, c: Collection): string[] =>
  scope !== 'admin' && scope.fields ? [...SYSTEM_FIELDS, ...scope.fields] : [...SYSTEM_FIELDS, ...c.fields.map((f) => f.name)];

function scopeAst(scope: Scope, types: TypeMap): Ast | null {
  if (scope === 'admin' || !scope.filter || Object.keys(scope.filter).length === 0) return null;
  const ast = parseFilter(scope.filter);
  checkFilter(ast, types);
  return ast;
}

function inScope(item: Item, ast: Ast | null, types: TypeMap, ctx: EvalContext): boolean {
  return ast === null || matchesAst(item, ast, types, ctx);
}

function project(item: Item, fields: readonly string[]): Item {
  const out: Record<string, unknown> = {};
  for (const f of fields) if (f in item) out[f] = item[f];
  return out as Item;
}

/** What the caller may read back from a write: the readable fields, or just the system columns. */
function readBack(p: Principal, c: Collection, item: Item): Item {
  let fields: string[] = SYSTEM_FIELDS;
  try {
    fields = allowedFields(scopeFor(p, c.name, 'read'), c);
  } catch (e) {
    if (!(e instanceof HttpError)) throw e;
  }
  return project(item, fields);
}

function queryError(e: unknown): never {
  if (e instanceof QueryError) throw new HttpError(e.status, e.code, e.message, e.details);
  throw e;
}

const RFC3339 = /^\d{4}-\d{2}-\d{2}[Tt ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?([Zz]|[+-]\d{2}:\d{2})$/;
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function invalidValue(field: string, message: string): never {
  return fail(400, 'invalid_value', `invalid value for field '${field}': ${message}`, { field });
}

/** Convert one written value to its stored form, as the server does. */
function coerce(f: Field, v: unknown): unknown {
  if (v === null) {
    if (!f.nullable) invalidValue(f.name, 'null is not allowed (NOT NULL)');
    return null;
  }
  switch (f.type) {
    case 'string':
      if (typeof v !== 'string') return invalidValue(f.name, 'expected a string');
      if (v.length > 255) return invalidValue(f.name, 'at most 255 characters');
      return v;
    case 'text':
      return typeof v === 'string' ? v : invalidValue(f.name, 'expected a string');
    case 'integer':
    case 'bigint': {
      const n = typeof v === 'number' ? v : typeof v === 'string' && /^[+-]?\d+$/.test(v.trim()) ? Number(v) : NaN;
      if (!Number.isInteger(n)) return invalidValue(f.name, 'expected an integer');
      if (f.type === 'integer' && (n < -2147483648 || n > 2147483647)) return invalidValue(f.name, 'out of range for integer');
      return n;
    }
    case 'boolean':
      return typeof v === 'boolean' ? v : invalidValue(f.name, 'expected true or false');
    case 'decimal': {
      const s = typeof v === 'number' ? String(v) : typeof v === 'string' ? v.trim() : '';
      return /^[+-]?(\d+(\.\d*)?|\.\d+)$/.test(s) ? s : invalidValue(f.name, 'expected a decimal number');
    }
    case 'timestamp': {
      if (typeof v !== 'string' || !RFC3339.test(v)) return invalidValue(f.name, 'expected an RFC 3339 timestamp');
      const t = Date.parse(v);
      return Number.isNaN(t) ? invalidValue(f.name, 'expected an RFC 3339 timestamp') : new Date(t).toISOString();
    }
    case 'uuid':
      return typeof v === 'string' && UUID_RE.test(v) ? v.toLowerCase() : invalidValue(f.name, 'expected a UUID');
    case 'json':
      return v;
  }
}

function checkNoSystemFields(row: Record<string, unknown>): void {
  for (const k of SYSTEM_FIELDS) if (k in row) invalidValue(k, 'system fields cannot be written');
}

/**
 * Build the stored form of a write: validates names, applies the allow-list and presets, coerces.
 * `partial` rows (updates) keep untouched fields.
 */
function prepareWrite(
  c: Collection,
  scope: Scope,
  raw: unknown,
  ctx: EvalContext,
  existing: Item | null
): Record<string, unknown> {
  if (!isObj(raw)) fail(400, 'invalid_request', 'items must be JSON objects');
  const row = raw as Record<string, unknown>;
  checkNoSystemFields(row);
  const allowed = new Set(allowedFields(scope, c));
  for (const key of Object.keys(row)) {
    if (!c.fields.some((f) => f.name === key)) fail(422, 'unknown_field', `unknown field '${key}' in collection '${c.name}'`);
    if (!allowed.has(key)) fail(403, 'field_not_allowed', `field '${key}' is not allowed (not in the role's allow-list)`, { field: key });
  }
  const presets = scope !== 'admin' && scope.presets ? (resolveDeep(scope.presets, ctx) as Record<string, unknown>) : {};
  for (const key of Object.keys(presets)) {
    if (!c.fields.some((f) => f.name === key)) fail(422, 'unknown_field', `unknown field '${key}' in a preset`);
  }
  const merged = { ...row, ...presets };
  if (c.workflow === 'draft_publish') {
    for (const key of Object.keys(merged)) if (isWorkflowField(key)) invalidValue(key, 'managed by the workflow');
  }
  const out: Record<string, unknown> = {};
  for (const f of c.fields) {
    if (f.name in merged) out[f.name] = coerce(f, merged[f.name]);
    else if (!existing) {
      if (f.default !== null && f.default !== undefined) out[f.name] = coerce(f, f.default);
      else if (!f.nullable) fail(422, 'missing_field', `field '${f.name}' is required`);
      else out[f.name] = null;
    }
  }
  return out;
}

function checkUnique(c: Collection, rows: Record<string, unknown>[], skipId?: (string | null)[]): void {
  const existing = state.items[c.name] ?? [];
  for (const f of c.fields.filter((x) => x.unique)) {
    const seen = new Set<unknown>();
    rows.forEach((r, i) => {
      const v = r[f.name];
      if (v === null || v === undefined) return;
      const clash =
        seen.has(v) || existing.some((e) => e[f.name] === v && e.id !== (skipId?.[i] ?? null));
      if (clash) fail(409, 'conflict', 'a unique constraint was violated', { constraint: `c_${c.name}_${f.name}_key` });
      seen.add(v);
    });
  }
}

/** Scope + validation checks on rows about to be written (in-transaction checks). */
function checkWritten(scope: Scope, types: TypeMap, rows: Item[], ctx: EvalContext): void {
  if (scope === 'admin') return;
  const ast = scopeAst(scope, types);
  try {
    if (ast && rows.some((r) => !matchesAst(r, ast, types, ctx))) {
      fail(403, 'forbidden', 'the written row falls outside the rows this role may write');
    }
    if (scope.validation && Object.keys(scope.validation).length > 0) {
      const v = parseFilter(scope.validation);
      checkFilter(v, types);
      const bad = rows.filter((r) => !matchesAst(r, v, types, ctx)).length;
      if (bad > 0) fail(400, 'validation_failed', `${bad} row(s) violate the role's validation rule`, { rows: bad });
    }
  } catch (e) {
    queryError(e);
  }
}

function listItems(p: Principal, c: Collection, query: URLSearchParams): Response {
  for (const k of query.keys()) {
    if (!['fields', 'filter', 'sort', 'limit', 'offset', 'meta'].includes(k)) fail(400, 'invalid_request', `unknown query parameter '${k}'`);
  }
  const scope = scopeFor(p, c.name, 'read');
  const types = typesOf(c);
  const ctx = evalContext(p);
  const readable = allowedFields(scope, c);
  const mustRead = (field: string) => {
    if (!(field in types)) fail(422, 'unknown_field', `unknown field '${field}' in collection '${c.name}'`);
    if (!readable.includes(field)) fail(403, 'field_not_allowed', `field '${field}' is not allowed`, { field });
  };

  const fieldsParam = query.get('fields');
  let fields = readable;
  if (fieldsParam !== null && fieldsParam !== '*') {
    fields = fieldsParam.split(',').map((s) => s.trim()).filter(Boolean);
    fields.forEach(mustRead);
  }

  let rows = visibleRows(p, c, scope);
  try {
    const filterParam = query.get('filter');
    if (filterParam) {
      let raw: unknown;
      try {
        raw = JSON.parse(filterParam);
      } catch {
        fail(400, 'invalid_filter', 'filter is not valid JSON');
      }
      const ast = parseFilter(raw);
      checkFilter(ast, types);
      new Set(filterFieldNames(ast)).forEach(mustRead);
      rows = rows.filter((r) => matchesAst(r, ast, types, ctx));
    }
    const sortParam = query.get('sort');
    const sort = sortParam ? sortParam.split(',').map((s) => s.trim()).filter(Boolean) : ['created_at'];
    sort.forEach((s) => mustRead(s.replace(/^-/, '')));
    rows = sortItems(rows, sort, types);
  } catch (e) {
    queryError(e);
  }

  const limitParam = query.get('limit');
  const offsetParam = query.get('offset');
  const limit = limitParam === null ? 100 : Number(limitParam);
  const offset = offsetParam === null ? 0 : Number(offsetParam);
  if (!Number.isInteger(limit) || limit < 0) fail(400, 'invalid_request', 'limit must be a non-negative integer');
  if (limit > 1000) fail(400, 'limit_exceeded', 'limit is at most 1000');
  if (!Number.isInteger(offset) || offset < 0) fail(400, 'invalid_request', 'offset must be a non-negative integer');

  const meta = query.get('meta');
  const page = rows.slice(offset, offset + limit).map((r) => project(r, fields));
  return data(200, page, meta === 'total_count' || meta === '*' ? { total_count: rows.length } : undefined);
}

/** Rows a single-item or bulk operation may touch: in the permission scope. */
function visibleRows(p: Principal, c: Collection, scope: Scope): Item[] {
  const types = typesOf(c);
  const ctx = evalContext(p);
  try {
    const ast = scopeAst(scope, types);
    const rows = (state.items[c.name] ?? []).filter((r) => inScope(r, ast, types, ctx));
    if (c.workflow !== 'draft_publish' || scope === 'admin' || scope.action !== 'read') return rows;
    const draftScopes = rolePermissions(p)
      .filter((perm) => perm.collection === c.name && ['create', 'update', 'publish'].includes(perm.action))
      .map((perm) => scopeAst(perm, types));
    return rows.filter((r) => r.status === 'published' || draftScopes.some((filter) => inScope(r, filter, types, ctx)));
  } catch (e) {
    return queryError(e);
  }
}

function createItems(p: Principal, c: Collection, body: unknown): Response {
  const scope = scopeFor(p, c.name, 'create');
  const ctx = evalContext(p);
  const types = typesOf(c);
  const isBatch = Array.isArray(body);
  const list = isBatch ? (body as unknown[]) : [body];
  if (list.length === 0) fail(400, 'invalid_operation', 'at least one item is required');
  if (list.length > 1000) fail(400, 'limit_exceeded', 'at most 1000 items per request');
  try {
    const prepared = list.map((r) => prepareWrite(c, scope, r, ctx, null));
    checkUnique(c, prepared);
    const stamp = nowIso();
    const rows: Item[] = prepared.map((r) => ({ id: uuid(), created_at: stamp, updated_at: stamp, ...r }));
    checkWritten(scope, types, rows, ctx);
    state.items[c.name] = [...(state.items[c.name] ?? []), ...rows];
    const out = rows.map((r) => readBack(p, c, r));
    return data(201, isBatch ? out : out[0]);
  } catch (e) {
    return queryError(e);
  }
}

function getItem(p: Principal, c: Collection, id: string, query: URLSearchParams): Response {
  for (const k of query.keys()) if (k !== 'fields') fail(400, 'invalid_request', `unknown query parameter '${k}'`);
  const scope = scopeFor(p, c.name, 'read');
  const item = visibleRows(p, c, scope).find((r) => r.id === id);
  if (!item) return fail(404, 'not_found', 'item not found');
  const readable = allowedFields(scope, c);
  const param = query.get('fields');
  let fields = readable;
  if (param !== null && param !== '*') {
    fields = param.split(',').map((s) => s.trim()).filter(Boolean);
    for (const f of fields) {
      if (!readable.includes(f)) fail(403, 'field_not_allowed', `field '${f}' is not allowed`, { field: f });
    }
  }
  return data(200, project(item, fields));
}

function applyUpdate(p: Principal, c: Collection, scope: Scope, targets: Item[], patch: unknown): Item[] {
  const ctx = evalContext(p);
  const types = typesOf(c);
  if (!isObj(patch) || Object.keys(patch).length === 0) fail(400, 'invalid_operation', 'a patch needs at least one field');
  try {
    const prepared = targets.map((t) => ({ t, row: prepareWrite(c, scope, patch, ctx, t) }));
    const merged = prepared.map(({ t, row }) => ({ ...t, ...row, updated_at: nowIso() }) as Item);
    checkUnique(c, merged, targets.map((t) => t.id));
    checkWritten(scope, types, merged, ctx);
    merged.forEach((m, i) => {
      const list = state.items[c.name];
      list[list.indexOf(targets[i])] = m;
    });
    return merged;
  } catch (e) {
    return queryError(e);
  }
}

/** Bulk target selection: exactly one of `keys` / `filter`. */
function bulkTargets(p: Principal, c: Collection, scope: Scope, b: Record<string, unknown>): Item[] {
  const hasKeys = 'keys' in b;
  const hasFilter = 'filter' in b;
  if (hasKeys === hasFilter) fail(400, 'invalid_operation', 'give exactly one of keys or filter');
  const visible = visibleRows(p, c, scope);
  if (hasKeys) {
    if (!Array.isArray(b.keys)) fail(400, 'invalid_request', 'keys must be an array');
    const keys = b.keys as unknown[];
    if (keys.length > 1000) fail(400, 'limit_exceeded', 'at most 1000 keys');
    return visible.filter((r) => keys.includes(r.id));
  }
  if (!isObj(b.filter) || Object.keys(b.filter).length === 0) fail(400, 'invalid_operation', 'an empty filter never means every row');
  try {
    const ast = parseFilter(b.filter);
    const types = typesOf(c);
    checkFilter(ast, types);
    const ctx = evalContext(p);
    return visible.filter((r) => matchesAst(r, ast, types, ctx));
  } catch (e) {
    return queryError(e);
  }
}

function handleItems(method: string, path: string, query: URLSearchParams, body: unknown, p: Principal): Response | null {
  const m = /^\/items\/([^/]+)(?:\/([^/]+))?$/.exec(path);
  if (!m) return null;
  const name = decodeURIComponent(m[1]);
  const id = m[2] ? decodeURIComponent(m[2]) : null;
  const action: PermissionAction = method === 'GET' ? 'read' : method === 'POST' ? 'create' : method === 'DELETE' ? 'delete' : 'update';
  // Permission first: callers without access must not learn which collections exist.
  scopeFor(p, name, action);
  const c = collectionOf(name);

  if (!id) {
    if (method === 'GET') return listItems(p, c, query);
    if (method === 'POST') return createItems(p, c, body);
    if (method === 'PATCH') {
      const b = bodyObject(body);
      const s = scopeFor(p, name, 'update');
      const targets = bulkTargets(p, c, s, b);
      if (!('data' in b)) fail(400, 'invalid_request', 'data is required');
      if (targets.length === 0) return data(200, []);
      return data(200, applyUpdate(p, c, s, targets, b.data).map((r) => readBack(p, c, r)));
    }
    if (method === 'DELETE') {
      const b = bodyObject(body);
      const s = scopeFor(p, name, 'delete');
      const targets = bulkTargets(p, c, s, b);
      state.items[c.name] = state.items[c.name].filter((r) => !targets.includes(r));
      return noContent();
    }
    return null;
  }

  if (method === 'GET') return getItem(p, c, id, query);
  if (method === 'PATCH') {
    const s = scopeFor(p, name, 'update');
    const target = visibleRows(p, c, s).find((r) => r.id === id);
    if (!target) return fail(404, 'not_found', 'item not found');
    return data(200, readBack(p, c, applyUpdate(p, c, s, [target], body)[0]));
  }
  if (method === 'DELETE') {
    const s = scopeFor(p, name, 'delete');
    const target = visibleRows(p, c, s).find((r) => r.id === id);
    if (!target) return fail(404, 'not_found', 'item not found');
    state.items[c.name] = state.items[c.name].filter((r) => r !== target);
    return noContent();
  }
  return null;
}

/* -------------------------------------------------------------- administration */

const PUBLIC_ROLE = {
  id: 'public',
  name: 'Public',
  description: 'Permissions of anonymous callers and users without a role',
  admin_access: false,
  app_access: false,
  is_system: true
};

function roleOf(id: string): MockRole | typeof PUBLIC_ROLE {
  if (id === 'public') return PUBLIC_ROLE;
  return state.roles.find((r) => r.id === id) ?? fail(404, 'not_found', 'role not found');
}

function strField(b: Record<string, unknown>, key: string, required = false): string | undefined {
  const v = b[key];
  if (v === undefined) {
    if (required) fail(422, 'validation_error', `${key} is required`);
    return undefined;
  }
  if (typeof v !== 'string') return fail(422, 'validation_error', `${key} must be a string`);
  return v;
}

function checkKnownKeys(b: Record<string, unknown>, allowed: string[]): void {
  for (const k of Object.keys(b)) if (!allowed.includes(k)) fail(422, 'validation_error', `unknown field '${k}' in the request body`);
}

function validatePermissions(raw: unknown): Permission[] {
  if (!Array.isArray(raw)) return fail(422, 'validation_error', 'permissions must be an array');
  const seen = new Set<string>();
  return raw.map((r, i) => {
    if (!isObj(r)) return fail(422, 'validation_error', `permission ${i} must be an object`);
    if (typeof r.collection !== 'string' || !r.collection) fail(422, 'validation_error', `permission ${i}: collection is required`);
    if (!(PERMISSION_ACTIONS as readonly string[]).includes(r.action as string)) fail(422, 'validation_error', `permission ${i}: action must be one of ${PERMISSION_ACTIONS.join(', ')}`);
    if (r.fields != null && !(Array.isArray(r.fields) && r.fields.every((f) => typeof f === 'string'))) fail(422, 'validation_error', `permission ${i}: fields must be null or an array of names`);
    for (const key of ['filter', 'validation'] as const) {
      const v = r[key];
      if (v == null) continue;
      if (!isObj(v)) fail(422, 'validation_error', `permission ${i}: ${key} must be null or an object`);
      try {
        parseFilter(v);
      } catch (e) {
        if (e instanceof QueryError) fail(422, 'validation_error', `permission ${i}: ${key} is not a valid filter: ${e.message}`);
        throw e;
      }
    }
    if (r.presets != null && !isObj(r.presets)) fail(422, 'validation_error', `permission ${i}: presets must be null or an object`);
    const key = `${r.collection}:${r.action}`;
    if (seen.has(key)) fail(409, 'duplicate_permission', `duplicate permission for ${r.collection} ${r.action}`);
    seen.add(key);
    return {
      collection: r.collection as string,
      action: r.action as PermissionAction,
      fields: (r.fields as string[] | null | undefined) ?? null,
      filter: (r.filter as Record<string, unknown> | null | undefined) ?? null,
      validation: (r.validation as Record<string, unknown> | null | undefined) ?? null,
      presets: (r.presets as Record<string, unknown> | null | undefined) ?? null
    };
  });
}

function approvalLevelOf(b: Record<string, unknown>): ApprovalLevel | undefined {
  if (b.approve_change_sets === undefined) return undefined;
  if (!(APPROVAL_LEVELS as readonly unknown[]).includes(b.approve_change_sets)) {
    return fail(422, 'validation_error', `approve_change_sets must be one of ${APPROVAL_LEVELS.join(', ')}`);
  }
  return b.approve_change_sets as ApprovalLevel;
}

function handleRoles(method: string, path: string, body: unknown): Response | null {
  const m = /^\/roles(?:\/([^/]+)(\/permissions)?)?$/.exec(path);
  if (!m) return null;
  const id = m[1] ? decodeURIComponent(m[1]) : null;

  if (!id) {
    if (method === 'GET') return data(200, [...state.roles].sort((a, b) => a.name.localeCompare(b.name)));
    if (method === 'POST') {
      const b = bodyObject(body);
      checkKnownKeys(b, ['name', 'description', 'admin_access', 'app_access', 'approve_change_sets']);
      const name = strField(b, 'name', true)!.trim();
      if (!name) fail(422, 'validation_error', 'name must not be empty');
      if (state.roles.some((r) => r.name.toLowerCase() === name.toLowerCase()) || name.toLowerCase() === 'public') {
        fail(409, 'role_exists', `a role named '${name}' already exists`);
      }
      const stamp = nowIso();
      const role: MockRole = {
        id: uuid(),
        name,
        description: strField(b, 'description') ?? '',
        admin_access: b.admin_access === true,
        app_access: b.app_access === true || b.admin_access === true,
        is_system: false,
        approve_change_sets: approvalLevelOf(b) ?? 'none',
        created_at: stamp,
        updated_at: stamp
      };
      state.roles.push(role);
      state.permissions[role.id] = [];
      return data(201, role);
    }
    return null;
  }

  const role = roleOf(id);
  if (m[2]) {
    if (method === 'GET') return data(200, state.permissions[role.id] ?? []);
    if (method === 'PUT') {
      const perms = validatePermissions(body);
      state.permissions[role.id] = perms;
      return data(200, perms);
    }
    return null;
  }
  if (method === 'GET') return data(200, role);
  if (method === 'PATCH') {
    if (role.id === 'public') return fail(400, 'invalid_operation', 'the public role cannot be edited');
    const real = role as MockRole;
    const b = bodyObject(body);
    checkKnownKeys(b, ['name', 'description', 'admin_access', 'app_access', 'approve_change_sets']);
    const level = approvalLevelOf(b);
    if (level !== undefined) real.approve_change_sets = level;
    const name = strField(b, 'name');
    if (name !== undefined) {
      if (!name.trim()) fail(422, 'validation_error', 'name must not be empty');
      if (state.roles.some((r) => r !== real && r.name.toLowerCase() === name.trim().toLowerCase())) fail(409, 'role_exists', `a role named '${name}' already exists`);
      real.name = name.trim();
    }
    const desc = strField(b, 'description');
    if (desc !== undefined) real.description = desc;
    if (typeof b.admin_access === 'boolean') real.admin_access = b.admin_access;
    if (typeof b.app_access === 'boolean') real.app_access = b.app_access;
    if (real.admin_access) real.app_access = true;
    real.updated_at = nowIso();
    return data(200, real);
  }
  if (method === 'DELETE') {
    const real = role as MockRole;
    if (role.id === 'public' || real.is_system) fail(409, 'role_in_use', 'built-in roles cannot be deleted');
    if (state.users.some((u) => u.role_id === role.id)) fail(409, 'role_in_use', 'users still have this role');
    state.roles = state.roles.filter((r) => r !== real);
    delete state.permissions[real.id];
    return noContent();
  }
  return null;
}

function publicUser(u: MockAccount) {
  const { password, ...rest } = u;
  void password;
  return rest;
}

function handleUsers(method: string, path: string, query: URLSearchParams, body: unknown, p: Principal): Response | null {
  if (method === 'GET' && path === '/users/me') return me(p);
  const m = /^\/users(?:\/([^/]+))?$/.exec(path);
  if (!m) return null;
  requireAdmin(p);
  const id = m[1] ? decodeURIComponent(m[1]) : null;

  if (!id) {
    if (method === 'GET') {
      const limit = query.get('limit') === null ? 100 : Number(query.get('limit'));
      const offset = query.get('offset') === null ? 0 : Number(query.get('offset'));
      if (!Number.isInteger(limit) || limit < 1 || limit > 1000) fail(400, 'invalid_request', 'limit must be 1..1000');
      if (!Number.isInteger(offset) || offset < 0) fail(400, 'invalid_request', 'offset must be >= 0');
      const sorted = [...state.users].sort((a, b) => a.email.localeCompare(b.email));
      return data(200, sorted.slice(offset, offset + limit).map(publicUser));
    }
    if (method === 'POST') {
      const b = bodyObject(body);
      checkKnownKeys(b, ['email', 'password', 'first_name', 'last_name', 'role_id']);
      const email = strField(b, 'email', true)!.trim();
      if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(email)) fail(422, 'validation_error', 'email is not valid');
      if (state.users.some((u) => u.email.toLowerCase() === email.toLowerCase())) fail(409, 'user_exists', 'a user with this email already exists');
      const password = strField(b, 'password');
      if (password !== undefined && password.length < 8) fail(422, 'weak_password', 'password must be at least 8 characters');
      const roleId = b.role_id == null ? null : strField(b, 'role_id')!;
      if (roleId && !state.roles.some((r) => r.id === roleId)) fail(422, 'validation_error', 'unknown role_id');
      const stamp = nowIso();
      const user: MockAccount = {
        id: uuid(),
        email,
        password: password ?? null,
        first_name: strField(b, 'first_name') ?? null,
        last_name: strField(b, 'last_name') ?? null,
        status: password === undefined ? 'invited' : 'active',
        role_id: roleId,
        created_at: stamp,
        updated_at: stamp,
        last_login_at: null
      };
      state.users.push(user);
      return data(201, publicUser(user));
    }
    return null;
  }

  const user = state.users.find((u) => u.id === id) ?? fail(404, 'not_found', 'user not found');
  if (method === 'GET') return data(200, publicUser(user));
  if (method === 'PATCH') {
    const b = bodyObject(body);
    checkKnownKeys(b, ['email', 'first_name', 'last_name', 'role_id', 'status', 'password']);
    if (b.email !== undefined) {
      const email = strField(b, 'email')!.trim();
      if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(email)) fail(422, 'validation_error', 'email is not valid');
      if (state.users.some((u) => u !== user && u.email.toLowerCase() === email.toLowerCase())) fail(409, 'user_exists', 'a user with this email already exists');
      user.email = email;
    }
    if ('first_name' in b) user.first_name = b.first_name === null ? null : (strField(b, 'first_name') ?? null);
    if ('last_name' in b) user.last_name = b.last_name === null ? null : (strField(b, 'last_name') ?? null);
    if ('role_id' in b) {
      const rid = b.role_id === null ? null : strField(b, 'role_id')!;
      if (rid && !state.roles.some((r) => r.id === rid)) fail(422, 'validation_error', 'unknown role_id');
      user.role_id = rid;
    }
    if (b.status !== undefined) {
      if (b.status !== 'active' && b.status !== 'suspended') fail(422, 'validation_error', 'status must be active or suspended');
      user.status = b.status as 'active' | 'suspended';
      if (b.status === 'suspended') revokeSessionsOf(user.id);
    }
    if (b.password !== undefined) {
      const pw = strField(b, 'password')!;
      if (pw.length < 8) fail(422, 'weak_password', 'password must be at least 8 characters');
      user.password = pw;
      if (user.status === 'invited') user.status = 'active';
      revokeSessionsOf(user.id);
    }
    user.updated_at = nowIso();
    return data(200, publicUser(user));
  }
  if (method === 'DELETE') {
    state.users = state.users.filter((u) => u !== user);
    state.tokens = state.tokens.filter((t) => t.user_id !== user.id);
    const gone = new Set(state.agents.filter((a) => a.owner_user_id === user.id).map((a) => a.id));
    state.agents = state.agents.filter((a) => !gone.has(a.id));
    state.agentTokens = state.agentTokens.filter((t) => !gone.has(t.agent_id));
    revokeSessionsOf(user.id);
    return noContent();
  }
  return null;
}

function publicToken(t: StoredToken): ApiToken {
  const { secret, ...rest } = t;
  void secret;
  return rest;
}

function handleTokens(method: string, path: string, query: URLSearchParams, body: unknown, p: Principal): Response | null {
  const m = /^\/tokens(?:\/([^/]+))?$/.exec(path);
  if (!m) return null;
  const admin = requireAdmin(p);
  const id = m[1] ? decodeURIComponent(m[1]) : null;
  if (!id) {
    if (method === 'GET') {
      const userId = query.get('user_id') ?? admin.user.id;
      const list = state.tokens.filter((t) => t.user_id === userId).sort((a, b) => b.created_at.localeCompare(a.created_at));
      return data(200, list.map(publicToken));
    }
    if (method === 'POST') {
      const b = bodyObject(body);
      checkKnownKeys(b, ['name', 'user_id', 'expires_at']);
      const name = strField(b, 'name', true)!.trim();
      if (!name) fail(422, 'validation_error', 'name must not be empty');
      const userId = strField(b, 'user_id') ?? admin.user.id;
      if (!state.users.some((u) => u.id === userId)) fail(404, 'not_found', 'user not found');
      const expires = strField(b, 'expires_at');
      if (expires !== undefined && (Number.isNaN(Date.parse(expires)) || Date.parse(expires) <= Date.now())) {
        fail(422, 'validation_error', 'expires_at must be a future RFC 3339 timestamp');
      }
      const random = randomToken(40);
      const token: StoredToken = {
        id: uuid(),
        user_id: userId,
        name,
        prefix: random.slice(0, 8),
        created_at: nowIso(),
        expires_at: expires ? new Date(Date.parse(expires)).toISOString() : null,
        last_used_at: null,
        revoked_at: null,
        secret: `ochna_pat_${random}`
      };
      state.tokens.push(token);
      return data(201, { ...publicToken(token), token: token.secret });
    }
    return null;
  }
  const token = state.tokens.find((t) => t.id === id) ?? fail(404, 'not_found', 'token not found');
  if (method === 'DELETE') {
    token.revoked_at ??= nowIso();
    return noContent();
  }
  return null;
}

/* ----------------------------------------------------------------------- agents */

const AGENT_TOKEN_TTL_MS = 24 * 3_600_000;

function publicAgentToken(t: StoredAgentToken): AgentToken {
  const { secret, ...rest } = t;
  void secret;
  return rest;
}

function nullableInt(b: Record<string, unknown>, key: string): number | null | undefined {
  const v = b[key];
  if (v === undefined || v === null) return v as null | undefined;
  if (typeof v !== 'number' || !Number.isInteger(v) || v < 0) fail(422, 'invalid_input', `${key} must be a non-negative integer`);
  return v as number;
}

/** Validates and applies agent fields shared by create and update. */
function applyAgentFields(agent: Agent, b: Record<string, unknown>): void {
  if (b.name !== undefined) {
    const name = strField(b, 'name')!.trim();
    if (!name || name.length > 100) fail(422, 'invalid_input', 'agent name must be 1 to 100 characters');
    agent.name = name;
  }
  if (b.description !== undefined) agent.description = strField(b, 'description')!.trim();
  if (b.owner_user_id !== undefined) {
    const owner = strField(b, 'owner_user_id')!;
    if (!state.users.some((u) => u.id === owner)) fail(404, 'not_found', 'user not found');
    agent.owner_user_id = owner;
  }
  if (b.autonomy_level !== undefined) {
    const level = strField(b, 'autonomy_level')!;
    if (!(AUTONOMY_LEVELS as readonly string[]).includes(level)) fail(422, 'validation_error', `unknown autonomy level '${level}'`);
    agent.autonomy_level = level as Agent['autonomy_level'];
  }
  if (b.status !== undefined) {
    if (b.status !== 'active' && b.status !== 'paused') fail(422, 'validation_error', 'status must be active or paused');
    agent.status = b.status as Agent['status'];
  }
  if ('cap_role_id' in b) {
    const cap = b.cap_role_id === null ? null : strField(b, 'cap_role_id')!;
    if (cap && !state.roles.some((r) => r.id === cap)) fail(404, 'not_found', 'role not found');
    agent.cap_role_id = cap;
  }
  const runs = nullableInt(b, 'max_runs_per_day');
  if (runs !== undefined) agent.max_runs_per_day = runs;
  const toks = nullableInt(b, 'max_tokens_per_day');
  if (toks !== undefined) agent.max_tokens_per_day = toks;
  const calls = nullableInt(b, 'max_tool_calls_per_day');
  if (calls !== undefined) agent.max_tool_calls_per_day = calls;
}

const AGENT_KEYS = ['name', 'description', 'owner_user_id', 'autonomy_level', 'cap_role_id', 'max_runs_per_day', 'max_tokens_per_day', 'max_tool_calls_per_day'];

/** An agent with today's counters next to its budgets. */
function withUsage(agent: Agent): Agent {
  const u = state.engine.usageOf(agent.id);
  return {
    ...agent,
    usage: { day: u.day, resets_at: state.engine.resetsAt(), proposals: u.proposals, tool_calls: u.tool_calls, proposals_denied: u.proposals_denied, tool_calls_denied: u.tool_calls_denied }
  };
}

function handleAgents(method: string, path: string, body: unknown, p: Principal): Response | null {
  const m = /^\/agents(?:\/([^/]+)(?:\/(pause|resume|tokens)(?:\/([^/]+))?)?)?$/.exec(path);
  if (!m) return null;
  if (method === 'GET' && path === '/agents/mine') {
    const me = requireUser(p);
    if (me.agent) fail(403, 'forbidden', 'an agent cannot list agents');
    return data(200, state.agents.filter((a) => a.owner_user_id === me.user.id).map(withUsage));
  }
  const admin = requireAdmin(p);
  const id = m[1] ? decodeURIComponent(m[1]) : null;
  const sub = m[2] ?? null;
  const tokenId = m[3] ? decodeURIComponent(m[3]) : null;
  if (!id) {
    if (method === 'GET') return data(200, [...state.agents].sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase())).map(withUsage));
    if (method === 'POST') {
      const b = bodyObject(body);
      checkKnownKeys(b, AGENT_KEYS);
      strField(b, 'name', true);
      const stamp = nowIso();
      const agent: Agent = {
        id: uuid(),
        name: '',
        description: '',
        owner_user_id: admin.user.id,
        status: 'active',
        autonomy_level: 'draft',
        cap_role_id: null,
        max_runs_per_day: null,
        max_tokens_per_day: null,
        max_tool_calls_per_day: null,
        created_at: stamp,
        updated_at: stamp
      };
      applyAgentFields(agent, b);
      state.agents.push(agent);
      return data(201, agent);
    }
    return null;
  }
  const agent = state.agents.find((a) => a.id === id) ?? fail(404, 'not_found', 'agent not found');
  if (sub === null) {
    if (method === 'GET') return data(200, withUsage(agent));
    if (method === 'PATCH') {
      const b = bodyObject(body);
      checkKnownKeys(b, [...AGENT_KEYS, 'status']);
      if (Object.keys(b).length === 0) fail(400, 'invalid_operation', 'nothing to update');
      applyAgentFields(agent, b);
      agent.updated_at = nowIso();
      return data(200, agent);
    }
    if (method === 'DELETE') {
      state.agents = state.agents.filter((a) => a !== agent);
      state.agentTokens = state.agentTokens.filter((t) => t.agent_id !== agent.id);
      return noContent();
    }
    return null;
  }
  if ((sub === 'pause' || sub === 'resume') && method === 'POST' && !tokenId) {
    agent.status = sub === 'pause' ? 'paused' : 'active';
    agent.updated_at = nowIso();
    return data(200, agent);
  }
  if (sub !== 'tokens') return null;
  if (!tokenId) {
    if (method === 'GET') {
      const list = state.agentTokens.filter((t) => t.agent_id === agent.id).sort((a, b) => b.created_at.localeCompare(a.created_at));
      return data(200, list.map(publicAgentToken));
    }
    if (method === 'POST') {
      const b = bodyObject(body);
      checkKnownKeys(b, ['name', 'expires_at']);
      const name = strField(b, 'name', true)!.trim();
      if (!name) fail(422, 'invalid_input', 'token name must be 1 to 100 characters');
      const expires = strField(b, 'expires_at');
      if (expires !== undefined && (Number.isNaN(Date.parse(expires)) || Date.parse(expires) <= Date.now())) {
        fail(422, 'invalid_input', 'expiry must be in the future');
      }
      const random = randomToken(40);
      const token: StoredAgentToken = {
        id: uuid(),
        agent_id: agent.id,
        name,
        prefix: random.slice(0, 8),
        created_at: nowIso(),
        expires_at: new Date(expires ? Date.parse(expires) : Date.now() + AGENT_TOKEN_TTL_MS).toISOString(),
        last_used_at: null,
        revoked_at: null,
        secret: `ochna_agt_${random}`
      };
      state.agentTokens.push(token);
      return data(201, { ...publicAgentToken(token), token: token.secret });
    }
    return null;
  }
  const token = state.agentTokens.find((t) => t.id === tokenId && t.agent_id === agent.id) ?? fail(404, 'not_found', 'agent token not found');
  if (method === 'DELETE') {
    token.revoked_at ??= nowIso();
    return noContent();
  }
  return null;
}


/* ------------------------------------------------------------------ change sets */

/** Run engine code and turn its errors into the HTTP errors of the server. */
function engine<T>(fn: () => T): T {
  try {
    return fn();
  } catch (e) {
    if (e instanceof EngineError) throw new HttpError(e.status, e.code, e.message, e.details, e.code === 'agent_budget_exceeded' ? { 'Retry-After': '3600' } : {});
    throw e;
  }
}

function handleChangeSets(method: string, path: string, query: URLSearchParams, body: unknown, p: Principal): Response | null {
  const m = /^\/change-sets(?:\/([^/]+)(?:\/(activity|approve|reject|undo))?)?$/.exec(path);
  if (!m) return null;
  const c = callerOf(p);
  const e = state.engine;
  const id = m[1] ? decodeURIComponent(m[1]) : null;
  const sub = m[2] ?? null;
  if (!id) {
    if (method === 'GET') {
      const status = query.get('status');
      const risk = query.get('risk');
      if (risk && !['instant', 'rewrite', 'destructive'].includes(risk)) fail(400, 'invalid_request', `unknown risk class '${risk}'`);
      return data(200, e.list(c, { status, risk, author: query.get('author'), agent: query.get('agent'), limit: Number(query.get('limit') ?? 50) }));
    }
    if (method === 'POST') {
      const b = bodyObject(body);
      const out = engine(() =>
        e.propose(c, { title: typeof b.title === 'string' ? b.title : '', reason: typeof b.reason === 'string' ? b.reason : '', ops: (Array.isArray(b.ops) ? b.ops : []) as never })
      );
      return data(201, { change_set: out.set, plan: out.plan, decision: out.decision, applied: out.applied });
    }
    return null;
  }
  if (!sub && method === 'GET') return data(200, engine(() => e.get(id, c)));
  if (sub === 'activity' && method === 'GET') return data(200, engine(() => e.trail(id, c)));
  if (sub === 'approve' && method === 'POST') return data(200, engine(() => e.approve(id, c)));
  if (sub === 'reject' && method === 'POST') {
    const b = isObj(body) ? body : {};
    return data(200, engine(() => e.reject(id, c, typeof b.note === 'string' ? b.note : null)));
  }
  if (sub === 'undo' && method === 'POST') {
    const out = engine(() => e.undo(id, c));
    return data(201, { change_set: out.set, applied: out.applied });
  }
  return null;
}

/* -------------------------------------------------------------------------- mcp */

const MCP_TOOLS = [
  { name: 'describe_collection', description: 'Describe one collection: its fields and types.', inputSchema: { type: 'object', properties: { collection: { type: 'string' } }, required: ['collection'] } },
  { name: 'propose_changes', description: 'Propose a change set (schema or content changes) for a person to review.', inputSchema: { type: 'object', properties: { title: { type: 'string' }, reason: { type: 'string' }, ops: { type: 'array' } }, required: ['title', 'ops'] } },
  { name: 'get_change_set', description: 'Read one change set the agent may see.', inputSchema: { type: 'object', properties: { id: { type: 'string' } }, required: ['id'] } },
  { name: 'list_change_sets', description: "List the agent's own change sets.", inputSchema: { type: 'object', properties: { status: { type: 'string' }, limit: { type: 'number' } } } }
];

const rpcResult = (id: unknown, result: unknown) => json(200, { jsonrpc: '2.0', id, result });


function handleMcp(method: string, path: string, body: unknown, p: Principal): Response | null {
  if (path !== '/mcp') return null;
  if (method !== 'POST') return json(405, errorBody('method_not_allowed', 'the MCP endpoint takes POST requests'));
  const me = requireUser(p);
  const b = isObj(body) ? body : {};
  const id = b.id ?? null;
  const params = isObj(b.params) ? b.params : {};
  const answer = (res: Response) => res;
  const fromTool = (run: () => unknown): Response => {
    try {
      const value = run();
      return json(200, { jsonrpc: '2.0', id, result: { content: [{ type: 'text', text: JSON.stringify(value) }], structuredContent: value, isError: false } });
    } catch (err) {
      const he = err instanceof EngineError ? err : err instanceof HttpError ? err : null;
      if (!he) throw err;
      const error = { code: he.code, message: he.message, status: he.status, ...(he.details === undefined ? {} : { details: he.details }) };
      return json(200, { jsonrpc: '2.0', id, result: { content: [{ type: 'text', text: JSON.stringify({ error }) }], structuredContent: { error }, isError: true } });
    }
  };
  switch (b.method) {
    case 'initialize':
      return answer(rpcResult(id, { protocolVersion: '2025-11-25', capabilities: { tools: {} }, serverInfo: { name: 'ochna-mock', version: '0' } }));
    case 'tools/list':
      return answer(rpcResult(id, { tools: MCP_TOOLS }));
    case 'tools/call': {
      const name = String(params.name ?? '');
      const args = isObj(params.arguments) ? params.arguments : {};
      if (!MCP_TOOLS.some((t) => t.name === name)) return answer(json(200, { jsonrpc: '2.0', id, error: { code: -32602, message: `unknown tool '${name}'` } }));
      const c = callerOf(me);
      return fromTool(() => {
        if (c.agent) state.engine.consume(c.agent, 'tool_calls');
        switch (name) {
          case 'describe_collection': {
            const col = state.collections.find((x) => x.name === args.collection);
            if (!col) throw new EngineError(404, 'not_found', `collection '${String(args.collection)}' not found`);
            try {
              scopeFor(me, col.name, 'read');
            } catch (err) {
              if (err instanceof HttpError) throw new EngineError(403, 'forbidden', `no read access to '${col.name}'`);
              throw err;
            }
            return { name: col.name, fields: [...SYSTEM_FIELDS.map((n) => ({ name: n, system: true })), ...col.fields.map((f) => ({ name: f.name, type: f.type, nullable: f.nullable, unique: f.unique }))] };
          }
          case 'propose_changes': {
            const out = state.engine.propose(c, { title: String(args.title ?? ''), reason: String(args.reason ?? ''), ops: (Array.isArray(args.ops) ? args.ops : []) as never });
            return {
              id: out.set.id,
              status: out.set.status,
              risk: out.plan.risk,
              applied: out.applied,
              decision: out.decision,
              next_step: out.applied
                ? 'Applied: the change is live. A person can undo it.'
                : out.set.status === 'proposed'
                  ? `Not applied yet: a person must approve change set ${out.set.id} in Ochna before anything changes. Tell the user, and check back with get_change_set.`
                  : 'Refused: nothing was changed. Fix the problems in decision.reasons and propose again.',
              plan: out.plan,
              change_set: { id: out.set.id, title: out.set.title, status: out.set.status, risk: out.set.risk }
            };
          }
          case 'get_change_set': {
            const set = state.engine.get(String(args.id ?? ''), c);
            return { change_set: { id: set.id, title: set.title, status: set.status, risk: set.risk, applied_at: set.applied_at }, decision: set.decision, plan: set.plan };
          }
          default:
            return { change_sets: state.engine.list(c, { status: typeof args.status === 'string' ? args.status : null, limit: typeof args.limit === 'number' ? args.limit : 20 }).map((s) => ({ id: s.id, title: s.title, status: s.status, risk: s.risk })) };
        }
      });
    }
    default:
      return answer(json(200, { jsonrpc: '2.0', id, error: { code: -32601, message: `method not found: ${String(b.method)}` } }));
  }
}

/* ----------------------------------------------------------------------- router */

function readBody(init?: RequestInit): unknown {
  if (typeof init?.body !== 'string' || init.body === '') return undefined;
  try {
    return JSON.parse(init.body);
  } catch {
    return fail(400, 'invalid_request', 'request body is not valid JSON');
  }
}

function handle(method: string, url: URL, init?: RequestInit): Response {
  const path = url.pathname.replace(/\/+$/, '') || '/';
  const query = url.searchParams;
  const headers = new Headers(init?.headers);

  if (method === 'GET' && path === '/health') return json(200, { status: 'ok' });
  if (method === 'GET' && path === '/ready') return json(200, { status: 'ready', node_id: state.nodeId, version: state.version });

  const body = readBody(init);

  if (method === 'POST' && path === '/auth/login') return login(body);
  if (method === 'POST' && path === '/auth/refresh') return refresh(body);
  if (method === 'POST' && path === '/auth/logout') return logout(body);

  const p = authenticate(headers);

  const res =
    handleSchema(method, path, query, body, p) ??
    handleItems(method, path, query, body, p) ??
    handleUsers(method, path, query, body, p) ??
    (path.startsWith('/roles') ? (requireAdmin(p), handleRoles(method, path, body)) : null) ??
    handleTokens(method, path, query, body, p) ??
    handleAgents(method, path, body, p) ??
    handleChangeSets(method, path, query, body, p) ??
    handleMcp(method, path, body, p);
  return res ?? fail(404, 'not_found', `no route for ${method} ${path}`);
}

/** fetch-compatible entry point. */
export async function fakeBackendFetch(input: string, init?: RequestInit): Promise<Response> {
  if (config.latencyMs > 0) await new Promise((r) => setTimeout(r, config.latencyMs));
  try {
    return handle((init?.method ?? 'GET').toUpperCase(), new URL(input), init);
  } catch (e) {
    if (e instanceof HttpError) return json(e.status, errorBody(e.code, e.message, e.details), e.headers);
    if (e instanceof QueryError) return json(e.status, errorBody(e.code, e.message, e.details));
    return json(500, errorBody('internal_error', 'internal error'));
  }
}
