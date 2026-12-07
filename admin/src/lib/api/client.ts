import {
  ApiError,
  ConfirmationRequiredError,
  NetworkError,
  OchnaError,
  ProtocolError
} from './errors';
import {
  FIELD_TYPES,
  PLAN_CLASSES,
  type CreateCollectionInput,
  type FieldInput,
  type Health,
  type PlanResponse,
  type PlanStep,
  type Schema
} from './types';

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export interface ClientOptions {
  /** e.g. http://localhost:8080 (trailing slash tolerated). */
  baseUrl: string;
  /** Injected for tests / mock mode. Defaults to global fetch. */
  fetch?: FetchLike;
  /** Abort a request after this many ms. Default 10 000. */
  timeoutMs?: number;
}

export interface MutationOptions {
  /** Ask the server for the plan only; nothing is applied. */
  dryRun?: boolean;
  /** Acknowledge rewrite/destructive steps. */
  confirm?: boolean;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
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

function parsePlan(value: unknown): PlanStep[] | null {
  if (!Array.isArray(value)) return null;
  const steps: PlanStep[] = [];
  for (const raw of value) {
    if (!isRecord(raw) || typeof raw.sql !== 'string') return null;
    const cls = raw.class;
    if (typeof cls !== 'string' || !(PLAN_CLASSES as readonly string[]).includes(cls)) return null;
    steps.push({
      op: typeof raw.op === 'string' ? raw.op : '',
      sql: raw.sql,
      class: cls as PlanStep['class']
    });
  }
  return steps;
}

/** The plan may sit at the top level or under `error`. */
function planFromBody(body: unknown): PlanStep[] | null {
  if (!isRecord(body)) return null;
  const direct = parsePlan(body.plan);
  if (direct) return direct;
  if (isRecord(body.error)) return parsePlan(body.error.plan);
  return null;
}

function assertSchema(v: unknown): Schema {
  if (
    !isRecord(v) ||
    typeof v.version !== 'number' ||
    typeof v.node_id !== 'string' ||
    !Array.isArray(v.collections)
  ) {
    throw new ProtocolError('Malformed /schema response');
  }
  for (const c of v.collections) {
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
  return v as unknown as Schema;
}

function assertPlanResponse(v: unknown): PlanResponse {
  const plan = isRecord(v) ? parsePlan(v.plan) : null;
  if (!isRecord(v) || typeof v.version !== 'number' || !plan) {
    throw new ProtocolError('Malformed plan response');
  }
  return { version: v.version, plan };
}

export class OchnaClient {
  private readonly baseUrl: string;
  private readonly fetchImpl: FetchLike;
  private readonly timeoutMs: number;

  constructor(opts: ClientOptions) {
    this.baseUrl = opts.baseUrl.replace(/\/+$/, '');
    this.fetchImpl = opts.fetch ?? ((input, init) => fetch(input, init));
    this.timeoutMs = opts.timeoutMs ?? 10_000;
  }

  async health(): Promise<Health> {
    const body = await this.request('GET', '/health');
    if (!isRecord(body) || body.status !== 'ok') throw new ProtocolError('Unexpected /health body');
    return { status: 'ok' };
  }

  async getSchema(): Promise<Schema> {
    return assertSchema(await this.request('GET', '/schema'));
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
    if (opts.confirm) body.confirm = true;
    return assertPlanResponse(
      await this.request('POST', '/schema/collections', {
        body,
        query: opts.dryRun ? { dry_run: 'true' } : undefined
      })
    );
  }

  /** Add one field to an existing collection. */
  async addField(
    collection: string,
    field: FieldInput,
    opts: MutationOptions = {}
  ): Promise<PlanResponse> {
    const body: FieldInput & { confirm?: boolean } = { ...field };
    if (opts.confirm) body.confirm = true;
    return assertPlanResponse(
      await this.request('POST', `/schema/collections/${encodeURIComponent(collection)}/fields`, {
        body,
        query: opts.dryRun ? { dry_run: 'true' } : undefined
      })
    );
  }

  /** Drop a collection. Always destructive: the server wants `confirm: true`. */
  async deleteCollection(name: string, opts: { confirm?: boolean } = {}): Promise<PlanResponse> {
    return assertPlanResponse(
      await this.request('DELETE', `/schema/collections/${encodeURIComponent(name)}`, {
        body: { confirm: opts.confirm === true }
      })
    );
  }

  private async request(
    method: string,
    path: string,
    opts: { body?: unknown; query?: Record<string, string> } = {}
  ): Promise<unknown> {
    let url = this.baseUrl + path;
    if (opts.query) url += '?' + new URLSearchParams(opts.query).toString();

    const headers: Record<string, string> = { Accept: 'application/json' };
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

    if (res.ok) return parsed;

    if (res.status === 409) {
      const plan = planFromBody(parsed);
      if (plan) {
        throw new ConfirmationRequiredError(
          plan,
          extractMessage(parsed, 'This change needs explicit confirmation'),
          parsed
        );
      }
    }
    throw new ApiError(
      res.status,
      extractMessage(parsed, `${method} ${path} failed with HTTP ${res.status}`),
      parsed
    );
  }
}

export function createClient(opts: ClientOptions): OchnaClient {
  return new OchnaClient(opts);
}
