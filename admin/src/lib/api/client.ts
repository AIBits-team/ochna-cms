import {
  ApiError,
  ConfirmationRequiredError,
  NetworkError,
  OchnaError,
  ProtocolError,
  RateLimitedError,
  SessionExpiredError
} from './errors';
import { TokenStore } from './tokens';
import {
  FIELD_TYPES,
  PLAN_CLASSES,
  type Agent,
  type AgentInput,
  type WorkflowMode,
  type AgentToken,
  type ApiToken,
  type ChangeSet,
  type ChangeSetActivity,
  type ChangeSetFilter,
  type UndoResult,
  type CreateCollectionInput,
  type CreatedAgentToken,
  type CreatedToken,
  type CurrentUser,
  type FieldInput,
  type FieldPatch,
  type Health,
  type Item,
  type ListOptions,
  type ListResult,
  type Permission,
  type PlanResponse,
  type PlanStep,
  type Role,
  type RoleInput,
  type Schema,
  type TokenInput,
  type TokenPair,
  type User,
  type UserInput
} from './types';

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export interface ClientOptions {
  /** e.g. http://localhost:8080 (trailing slash tolerated). */
  baseUrl: string;
  /** Injected for tests / mock mode. Defaults to global fetch. */
  fetch?: FetchLike;
  /** Abort a request after this many ms. Default 10 000. */
  timeoutMs?: number;
  /** Token holder; created (memory only) when omitted. */
  tokens?: TokenStore;
}

export interface MutationOptions {
  /** Ask the server for the plan only; nothing is applied. */
  dryRun?: boolean;
  /** Acknowledge rewrite/destructive steps. */
  confirm?: boolean;
}

export function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** The `error` object of an error body, if it has the contract shape. */
function errorObject(body: unknown): Record<string, unknown> | null {
  return isRecord(body) && isRecord(body.error) ? body.error : null;
}

/** Pull a readable message out of the various error body shapes. */
export function extractMessage(body: unknown, fallback: string): string {
  if (typeof body === 'string' && body.trim()) return body.trim().slice(0, 300);
  if (isRecord(body)) {
    const err = body.error;
    if (typeof err === 'string') return err;
    if (isRecord(err) && typeof err.message === 'string') return err.message;
    if (typeof body.message === 'string') return body.message;
  }
  return fallback;
}

function parseOperation(raw: unknown): PlanStep | null {
  if (!isRecord(raw)) return null;
  const cls = raw.class;
  if (typeof cls !== 'string' || !(PLAN_CLASSES as readonly string[]).includes(cls)) return null;
  let sql: string;
  if (typeof raw.sql === 'string') sql = raw.sql;
  else if (Array.isArray(raw.sql) && raw.sql.every((s) => typeof s === 'string')) {
    sql = (raw.sql as string[]).join(';\n');
  } else return null;
  const op = typeof raw.kind === 'string' ? raw.kind : typeof raw.op === 'string' ? raw.op : '';
  const step: PlanStep = { op, sql, class: cls as PlanStep['class'] };
  if (typeof raw.description === 'string') step.description = raw.description;
  return step;
}

/** Parse `operations` (phase 0 doc) or the legacy `plan` array. */
function parseOperations(value: unknown): PlanStep[] | null {
  if (!Array.isArray(value)) return null;
  const steps: PlanStep[] = [];
  for (const raw of value) {
    const s = parseOperation(raw);
    if (!s) return null;
    steps.push(s);
  }
  return steps;
}

/** The change response may be bare, enveloped in `data`, or nested in `error`. */
function changeRoot(body: unknown): Record<string, unknown> | null {
  if (!isRecord(body)) return null;
  if (isRecord(body.data) && ('operations' in body.data || 'plan' in body.data)) return body.data;
  return body;
}

function planFromBody(body: unknown): PlanStep[] | null {
  const root = changeRoot(body);
  if (!root) return null;
  const direct = parseOperations(root.operations) ?? parseOperations(root.plan);
  if (direct) return direct;
  if (isRecord(root.error)) return parseOperations(root.error.operations) ?? parseOperations(root.error.plan);
  return null;
}

function assertPlanResponse(v: unknown): PlanResponse {
  const root = changeRoot(v);
  const plan = planFromBody(v);
  if (!root || typeof root.version !== 'number' || !plan) {
    throw new ProtocolError('Malformed plan response');
  }
  const res: PlanResponse = { version: root.version, plan };
  if (typeof root.applied === 'boolean') res.applied = root.applied;
  if (typeof root.dry_run === 'boolean') res.dryRun = root.dry_run;
  if (typeof root.confirmation_required === 'boolean') res.confirmationRequired = root.confirmation_required;
  return res;
}

function assertSchema(v: unknown): Schema {
  // Phase 0 returns the snapshot bare; phase 1 may wrap it in {data}.
  const root = isRecord(v) && isRecord(v.data) && !('collections' in v) ? v.data : v;
  if (
    !isRecord(root) ||
    typeof root.version !== 'number' ||
    typeof root.node_id !== 'string' ||
    !Array.isArray(root.collections)
  ) {
    throw new ProtocolError('Malformed /schema response');
  }
  for (const c of root.collections) {
    if (!isRecord(c) || typeof c.name !== 'string' || !Array.isArray(c.fields)) {
      throw new ProtocolError('Malformed collection in /schema response');
    }
    for (const f of c.fields) {
      if (
        !isRecord(f) ||
        typeof f.name !== 'string' ||
        !(FIELD_TYPES as readonly string[]).includes(f.type as string)
      ) {
        throw new ProtocolError(`Malformed field in collection "${c.name}"`);
      }
    }
  }
  return root as unknown as Schema;
}

/** Unwrap the `{data}` envelope. */
function data<T>(body: unknown): T {
  if (isRecord(body) && 'data' in body) return body.data as T;
  throw new ProtocolError('Response is missing the "data" envelope');
}

const enc = encodeURIComponent;

export class OchnaClient {
  readonly tokens: TokenStore;
  private readonly baseUrl: string;
  private readonly fetchImpl: FetchLike;
  private readonly timeoutMs: number;
  #refreshing: Promise<boolean> | null = null;
  /** Called once when the session can no longer be continued (refresh failed, 401). */
  onAuthLost: (() => void) | null = null;

  constructor(opts: ClientOptions) {
    this.baseUrl = opts.baseUrl.replace(/\/+$/, '');
    this.fetchImpl = opts.fetch ?? ((input, init) => fetch(input, init));
    this.timeoutMs = opts.timeoutMs ?? 10_000;
    this.tokens = opts.tokens ?? new TokenStore(null);
  }

  /* ---------------------------------------------------------- health */

  async health(): Promise<Health> {
    const { body } = await this.request('GET', '/health', { auth: false });
    if (!isRecord(body) || body.status !== 'ok') throw new ProtocolError('Unexpected /health body');
    return { status: 'ok' };
  }

  /* ------------------------------------------------------------ auth */

  /** Sign in and return the current user. */
  async login(email: string, password: string): Promise<CurrentUser> {
    const { body } = await this.request('POST', '/auth/login', { body: { email, password }, auth: false });
    this.tokens.set(parseTokenPair(body));
    try {
      return await this.me();
    } catch (e) {
      this.tokens.clear();
      throw e;
    }
  }

  async me(): Promise<CurrentUser> {
    const { body } = await this.request('GET', '/users/me');
    return data<CurrentUser>(body);
  }

  /** Revoke the refresh token (best effort) and forget all tokens. */
  async logout(): Promise<void> {
    const refresh = this.tokens.refresh;
    try {
      if (refresh) {
        await this.request('POST', '/auth/logout', { body: { refresh_token: refresh }, auth: false });
      }
    } catch {
      /* the server may be unreachable; local sign-out still happens */
    } finally {
      this.tokens.clear();
    }
  }

  /** Resume a session from the stored refresh token. Null when there is none or it is rejected. */
  async restore(): Promise<CurrentUser | null> {
    if (!this.tokens.refresh) return null;
    if (!(await this.refreshSession())) return null;
    try {
      return await this.me();
    } catch (e) {
      if (e instanceof SessionExpiredError) return null;
      throw e;
    }
  }

  /**
   * Exchange the refresh token for new tokens. Single-flight: concurrent
   * callers share one request. Returns false (and clears tokens) when refused.
   */
  refreshSession(): Promise<boolean> {
    if (!this.#refreshing) {
      this.#refreshing = this.#doRefresh().finally(() => {
        this.#refreshing = null;
      });
    }
    return this.#refreshing;
  }

  async #doRefresh(): Promise<boolean> {
    const refresh = this.tokens.refresh;
    if (!refresh) return false;
    try {
      const { body } = await this.request('POST', '/auth/refresh', {
        body: { refresh_token: refresh },
        auth: false
      });
      const pair = parseTokenPair(body);
      // Some servers do not rotate; keep the old refresh token then.
      this.tokens.set({ ...pair, refresh_token: pair.refresh_token || refresh });
      return true;
    } catch (e) {
      if (e instanceof ApiError) {
        this.tokens.clear();
        return false;
      }
      throw e; // network trouble: keep the tokens, the caller may retry later
    }
  }

  /* ---------------------------------------------------------- schema */

  async getSchema(): Promise<Schema> {
    return assertSchema((await this.request('GET', '/schema')).body);
  }

  /**
   * Create a collection. With `dryRun` returns the plan without applying.
   * Without `confirm`, a plan containing rewrite/destructive steps rejects with
   * ConfirmationRequiredError (HTTP 409).
   */
  async createCollection(
    input: Omit<CreateCollectionInput, 'confirm'>,
    opts: MutationOptions = {}
  ): Promise<PlanResponse> {
    const body: CreateCollectionInput = { name: input.name, fields: input.fields };
    if (input.workflow) body.workflow = input.workflow;
    if (input.description) body.description = input.description;
    if (input.agent_hint) body.agent_hint = input.agent_hint;
    if (opts.confirm) body.confirm = true;
    return assertPlanResponse(
      (await this.request('POST', '/schema/collections', { body, query: dry(opts) })).body
    );
  }

  async setWorkflow(collection: string, workflow: WorkflowMode, opts: MutationOptions = {}): Promise<PlanResponse> {
    const body = { workflow, ...(opts.confirm && { confirm: true }) };
    return assertPlanResponse(
      (await this.request('PATCH', `/schema/collections/${enc(collection)}`, { body, query: dry(opts) })).body
    );
  }

  /** Add one field to an existing collection. */
  async addField(collection: string, field: FieldInput, opts: MutationOptions = {}): Promise<PlanResponse> {
    const body: FieldInput & { confirm?: boolean } = { ...field };
    if (opts.confirm) body.confirm = true;
    return assertPlanResponse(
      (await this.request('POST', `/schema/collections/${enc(collection)}/fields`, { body, query: dry(opts) })).body
    );
  }

  /** Rename a field or change type / nullable / unique / default. */
  async updateField(
    collection: string,
    field: string,
    patch: FieldPatch,
    opts: MutationOptions = {}
  ): Promise<PlanResponse> {
    const body: FieldPatch & { confirm?: boolean } = { ...patch };
    if (opts.confirm) body.confirm = true;
    return assertPlanResponse(
      (
        await this.request('PATCH', `/schema/collections/${enc(collection)}/fields/${enc(field)}`, {
          body,
          query: dry(opts)
        })
      ).body
    );
  }

  /** Drop a field (destructive; the server wants confirm=true as a query flag). */
  async deleteField(collection: string, field: string, opts: MutationOptions = {}): Promise<PlanResponse> {
    return assertPlanResponse(
      (
        await this.request('DELETE', `/schema/collections/${enc(collection)}/fields/${enc(field)}`, {
          query: dry(opts, opts.confirm)
        })
      ).body
    );
  }

  /** Drop a collection. Always destructive: needs `confirm`. */
  async deleteCollection(name: string, opts: MutationOptions = {}): Promise<PlanResponse> {
    return assertPlanResponse(
      (
        await this.request('DELETE', `/schema/collections/${enc(name)}`, {
          query: dry(opts, opts.confirm)
        })
      ).body
    );
  }

  /* ----------------------------------------------------------- items */

  async listItems(collection: string, opts: ListOptions = {}): Promise<ListResult> {
    const query: Record<string, string> = {};
    if (opts.fields?.length) query.fields = opts.fields.join(',');
    if (opts.filter && Object.keys(opts.filter).length > 0) query.filter = JSON.stringify(opts.filter);
    if (opts.sort?.length) query.sort = opts.sort.join(',');
    if (opts.limit !== undefined) query.limit = String(opts.limit);
    if (opts.offset !== undefined) query.offset = String(opts.offset);
    if (opts.totalCount !== false) query.meta = 'total_count';
    const { body } = await this.request('GET', `/items/${enc(collection)}`, { query });
    const rows = data<Item[]>(body);
    if (!Array.isArray(rows)) throw new ProtocolError('Expected an array in "data"');
    const meta = isRecord(body) && isRecord(body.meta) ? body.meta : null;
    const total = meta && typeof meta.total_count === 'number' ? meta.total_count : null;
    return { data: rows, total };
  }

  async getItem(collection: string, id: string): Promise<Item> {
    return data<Item>((await this.request('GET', `/items/${enc(collection)}/${enc(id)}`)).body);
  }

  async createItem(collection: string, values: Record<string, unknown>): Promise<Item> {
    return data<Item>((await this.request('POST', `/items/${enc(collection)}`, { body: values })).body);
  }

  async updateItem(collection: string, id: string, values: Record<string, unknown>): Promise<Item> {
    return data<Item>(
      (await this.request('PATCH', `/items/${enc(collection)}/${enc(id)}`, { body: values })).body
    );
  }

  async deleteItem(collection: string, id: string): Promise<void> {
    await this.request('DELETE', `/items/${enc(collection)}/${enc(id)}`);
  }

  /** Delete several items in one request (`DELETE /items/{c}` with `{keys}`). */
  async deleteItems(collection: string, ids: readonly string[]): Promise<void> {
    if (ids.length === 0) return;
    await this.request('DELETE', `/items/${enc(collection)}`, { body: { keys: ids } });
  }

  /* ----------------------------------------------- roles / permissions */

  async listRoles(): Promise<Role[]> {
    return data<Role[]>((await this.request('GET', '/roles')).body);
  }

  async getRole(id: string): Promise<Role> {
    return data<Role>((await this.request('GET', `/roles/${enc(id)}`)).body);
  }

  async createRole(input: RoleInput & { name: string }): Promise<Role> {
    return data<Role>((await this.request('POST', '/roles', { body: input })).body);
  }

  async updateRole(id: string, input: RoleInput): Promise<Role> {
    return data<Role>((await this.request('PATCH', `/roles/${enc(id)}`, { body: input })).body);
  }

  async deleteRole(id: string): Promise<void> {
    await this.request('DELETE', `/roles/${enc(id)}`);
  }

  async getPermissions(roleId: string): Promise<Permission[]> {
    return data<Permission[]>((await this.request('GET', `/roles/${enc(roleId)}/permissions`)).body);
  }

  /** Replaces the whole permission list of the role. */
  async setPermissions(roleId: string, permissions: Permission[]): Promise<Permission[]> {
    return data<Permission[]>(
      (await this.request('PUT', `/roles/${enc(roleId)}/permissions`, { body: permissions })).body
    );
  }

  /* ----------------------------------------------------------- users */

  async listUsers(opts: { limit?: number; offset?: number } = {}): Promise<User[]> {
    const query: Record<string, string> = {};
    if (opts.limit !== undefined) query.limit = String(opts.limit);
    if (opts.offset !== undefined) query.offset = String(opts.offset);
    return data<User[]>((await this.request('GET', '/users', { query })).body);
  }

  /** Without a password the user is `invited` and cannot log in yet. */
  async createUser(input: UserInput & { email: string }): Promise<User> {
    return data<User>((await this.request('POST', '/users', { body: input })).body);
  }

  async updateUser(id: string, input: UserInput): Promise<User> {
    return data<User>((await this.request('PATCH', `/users/${enc(id)}`, { body: input })).body);
  }

  async deleteUser(id: string): Promise<void> {
    await this.request('DELETE', `/users/${enc(id)}`);
  }

  /* ---------------------------------------------------- API tokens */

  /** Tokens of `userId` (default: the caller), newest first. */
  async listTokens(userId?: string): Promise<ApiToken[]> {
    const query: Record<string, string> = {};
    if (userId) query.user_id = userId;
    return data<ApiToken[]>((await this.request('GET', '/tokens', { query })).body);
  }

  /** The secret (`token`) is only returned here; it cannot be read again. */
  async createToken(input: TokenInput): Promise<CreatedToken> {
    const raw = data<CreatedToken>((await this.request('POST', '/tokens', { body: input })).body);
    if (!isRecord(raw) || typeof raw.token !== 'string') {
      throw new ProtocolError('Token response carries no secret');
    }
    return raw;
  }

  async revokeToken(id: string): Promise<void> {
    await this.request('DELETE', `/tokens/${enc(id)}`);
  }

  /* -------------------------------------------------------- agents */

  async listAgents(): Promise<Agent[]> {
    return data<Agent[]>((await this.request('GET', '/agents')).body);
  }

  async createAgent(input: AgentInput & { name: string }): Promise<Agent> {
    return data<Agent>((await this.request('POST', '/agents', { body: input })).body);
  }

  async updateAgent(id: string, input: AgentInput): Promise<Agent> {
    return data<Agent>((await this.request('PATCH', `/agents/${enc(id)}`, { body: input })).body);
  }

  async deleteAgent(id: string): Promise<void> {
    await this.request('DELETE', `/agents/${enc(id)}`);
  }

  async pauseAgent(id: string): Promise<Agent> {
    return data<Agent>((await this.request('POST', `/agents/${enc(id)}/pause`)).body);
  }

  async resumeAgent(id: string): Promise<Agent> {
    return data<Agent>((await this.request('POST', `/agents/${enc(id)}/resume`)).body);
  }

  async listAgentTokens(agentId: string): Promise<AgentToken[]> {
    return data<AgentToken[]>((await this.request('GET', `/agents/${enc(agentId)}/tokens`)).body);
  }

  /** The secret (`token`) is only returned here. Without `expires_at` the server applies its default (24 h). */
  async createAgentToken(agentId: string, input: { name: string; expires_at?: string }): Promise<CreatedAgentToken> {
    const raw = data<CreatedAgentToken>(
      (await this.request('POST', `/agents/${enc(agentId)}/tokens`, { body: input })).body
    );
    if (!isRecord(raw) || typeof raw.token !== 'string') {
      throw new ProtocolError('Token response carries no secret');
    }
    return raw;
  }

  async revokeAgentToken(agentId: string, tokenId: string): Promise<void> {
    await this.request('DELETE', `/agents/${enc(agentId)}/tokens/${enc(tokenId)}`);
  }

  /** The caller's own agents with today's usage (any signed-in person). */
  async listMyAgents(): Promise<Agent[]> {
    return data<Agent[]>((await this.request('GET', '/agents/mine')).body);
  }

  /* ----------------------------------------------------------- change sets */

  async listChangeSets(f: ChangeSetFilter = {}): Promise<ChangeSet[]> {
    const query: Record<string, string> = {};
    if (f.status) query.status = f.status;
    if (f.risk) query.risk = f.risk;
    if (f.author) query.author = f.author;
    if (f.agent) query.agent = f.agent;
    if (f.limit !== undefined) query.limit = String(f.limit);
    if (f.offset !== undefined) query.offset = String(f.offset);
    return data<ChangeSet[]>((await this.request('GET', '/change-sets', { query })).body);
  }

  async getChangeSet(id: string): Promise<ChangeSet> {
    return data<ChangeSet>((await this.request('GET', `/change-sets/${enc(id)}`)).body);
  }

  async getChangeSetActivity(id: string): Promise<ChangeSetActivity[]> {
    return data<ChangeSetActivity[]>((await this.request('GET', `/change-sets/${enc(id)}/activity`)).body);
  }

  /** Approve and apply in one transaction. */
  async approveChangeSet(id: string): Promise<ChangeSet> {
    return data<ChangeSet>((await this.request('POST', `/change-sets/${enc(id)}/approve`, { body: {} })).body);
  }

  async rejectChangeSet(id: string, note?: string): Promise<ChangeSet> {
    const body = note?.trim() ? { note: note.trim() } : {};
    return data<ChangeSet>((await this.request('POST', `/change-sets/${enc(id)}/reject`, { body })).body);
  }

  async undoChangeSet(id: string): Promise<UndoResult> {
    const raw = data<{ change_set: ChangeSet; applied: boolean }>(
      (await this.request('POST', `/change-sets/${enc(id)}/undo`, { body: {} })).body
    );
    return { change_set: raw.change_set, applied: raw.applied === true };
  }

  /* ------------------------------------------------------- transport */

  /** Low level request with auth header, single refresh-and-retry, and error mapping. */
  async request(
    method: string,
    path: string,
    opts: { body?: unknown; query?: Record<string, string>; auth?: boolean; retried?: boolean } = {}
  ): Promise<{ status: number; body: unknown }> {
    const auth = opts.auth !== false;
    let url = this.baseUrl + path;
    if (opts.query && Object.keys(opts.query).length > 0) {
      url += '?' + new URLSearchParams(opts.query).toString();
    }

    const headers: Record<string, string> = { Accept: 'application/json' };
    const access = auth ? this.tokens.access : null;
    if (access) headers.Authorization = `Bearer ${access}`;
    const init: RequestInit = { method, headers };
    if (opts.body !== undefined) {
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(opts.body);
    }

    const controller = new AbortController();
    init.signal = controller.signal;
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);

    let res: Response;
    let text: string;
    try {
      res = await this.fetchImpl(url, init);
      text = await res.text();
    } catch (e) {
      if (e instanceof OchnaError) throw e;
      const aborted = controller.signal.aborted;
      throw new NetworkError(
        aborted ? `request timed out after ${this.timeoutMs} ms` : e instanceof Error ? e.message : String(e),
        { cause: e }
      );
    } finally {
      clearTimeout(timer);
    }

    let parsed: unknown = undefined;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch {
        if (res.ok) throw new ProtocolError(`Invalid JSON in response from ${path}`);
        parsed = text;
      }
    }

    if (res.ok) return { status: res.status, body: parsed };

    const err = errorObject(parsed);
    const code = typeof err?.code === 'string' ? err.code : undefined;

    if (res.status === 401 && auth) {
      if (code === 'token_expired' && !opts.retried && this.tokens.refresh) {
        if (await this.refreshSession()) return this.request(method, path, { ...opts, retried: true });
      }
      // Expired and could not refresh, or the token is simply invalid. A caller
      // that was never signed in (no access token) just gets the plain error.
      const hadSession = access !== null || this.tokens.refresh !== null;
      this.tokens.clear();
      if (!hadSession) {
        throw new ApiError(401, extractMessage(parsed, 'Authentication required'), parsed, { code, details: err?.details });
      }
      this.onAuthLost?.();
      throw new SessionExpiredError(undefined, parsed);
    }

    if (res.status === 429) {
      const details = isRecord(err?.details) ? err.details : null;
      const header = Number(res.headers.get('Retry-After'));
      const fromBody = details && typeof details.retry_after === 'number' ? details.retry_after : NaN;
      const retryAfter = Number.isFinite(header) && header > 0 ? header : Number.isFinite(fromBody) ? fromBody : 1;
      throw new RateLimitedError(
        Math.ceil(retryAfter),
        extractMessage(parsed, 'Too many attempts'),
        parsed,
        err?.details
      );
    }

    if (res.status === 409 && code !== 'migration_failed' && code !== 'conflict') {
      const plan = planFromBody(parsed);
      if (plan) {
        throw new ConfirmationRequiredError(
          plan,
          extractMessage(parsed, 'This change needs explicit confirmation'),
          parsed,
          code
        );
      }
    }
    throw new ApiError(
      res.status,
      extractMessage(parsed, `${method} ${path} failed with HTTP ${res.status}`),
      parsed,
      { code, details: err?.details }
    );
  }
}

/** `dry_run` and `confirm` query flags. `confirmOnly` is for DELETEs, which take no body. */
function dry(opts: MutationOptions, confirmQuery?: boolean): Record<string, string> | undefined {
  const q: Record<string, string> = {};
  if (opts.dryRun) q.dry_run = 'true';
  if (confirmQuery) q.confirm = 'true';
  return Object.keys(q).length ? q : undefined;
}

function parseTokenPair(body: unknown): TokenPair {
  const d = isRecord(body) && isRecord(body.data) ? body.data : null;
  if (!d || typeof d.access_token !== 'string') throw new ProtocolError('Malformed token response');
  return {
    access_token: d.access_token,
    refresh_token: typeof d.refresh_token === 'string' ? d.refresh_token : '',
    expires_in: typeof d.expires_in === 'number' ? d.expires_in : 0
  };
}

export function createClient(opts: ClientOptions): OchnaClient {
  return new OchnaClient(opts);
}
