/**
 * The change set engine of the mock backend (`docs/change-sets.md`, ADR-012, ADR-015) and the slice of
 * `/mcp` that agents use: `describe_collection`, `propose_changes`, `get_change_set`, `list_change_sets`.
 *
 * It mirrors the server's rules closely enough for the admin app to be developed and tested without a
 * server: the planner classes, the decision by autonomy level, designated approvers by risk class,
 * separation of duties, daily budgets and the activity trail. The state of the rest of the mock (schema,
 * items, users, roles, agents) is reached through a `Host`.
 */
import type {
  Agent,
  ApprovalLevel,
  ChangeOp,
  ChangeSet,
  ChangeSetAbilities,
  ChangeSetActivity,
  ChangeSetDecision,
  ChangeSetPlan,
  Collection,
  Field,
  Item,
  OpPlan,
  PlanClass,
  StoredChangeOp
} from '../api/types';
import type { MockAccount, MockRole } from './seed';

export interface Host {
  collections(): Collection[];
  items(): Record<string, Item[]>;
  users(): MockAccount[];
  roles(): MockRole[];
  agents(): Agent[];
  /** Bump the schema version after a schema change. */
  schemaChanged(): number;
  uuid(): string;
  nowIso(): string;
}

/** The caller as the change set engine needs to know them. */
export interface Caller {
  user: MockAccount;
  role: MockRole | null;
  /** Administrator, agents only when owner AND cap role are administrators. */
  admin: boolean;
  agent?: Agent;
  /** Which kind of credential (an API token is automation without a level). */
  credential: 'session' | 'api_token' | 'agent';
}

export class EngineError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly details?: unknown
  ) {
    super(message);
  }
}

const CLASS_RANK: Record<PlanClass, number> = { instant: 0, rewrite: 1, destructive: 2 };
const LEVEL_RANK: Record<ApprovalLevel, number> = { none: 0, instant: 1, rewrite: 2, destructive: 3 };
const worst = (a: PlanClass, b: PlanClass): PlanClass => (CLASS_RANK[a] >= CLASS_RANK[b] ? a : b);
const covers = (level: ApprovalLevel, risk: PlanClass) => level !== 'none' && LEVEL_RANK[level] >= CLASS_RANK[risk] + 1;
const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);

interface Stored extends ChangeSet {
  /** Inverse operations, kept even where the view redacts them. */
  inv: ChangeOp[][];
}

export interface BudgetUse {
  day: string;
  proposals: number;
  tool_calls: number;
  proposals_denied: number;
  tool_calls_denied: number;
}

export class ChangeSetEngine {
  sets: Stored[] = [];
  activity: Array<ChangeSetActivity & { setId: string | null }> = [];
  usage = new Map<string, BudgetUse>();
  #activityId = 0;

  constructor(readonly host: Host) {}

  /* ------------------------------------------------------------ people */

  approvalLevel(c: Caller): ApprovalLevel {
    if (c.agent) return 'none';
    if (c.admin) return 'destructive';
    return c.role?.approve_change_sets ?? 'none';
  }

  isAuthor(set: ChangeSet, c: Caller): boolean {
    if (c.agent) return set.author.kind === 'agent' && set.author.id === c.agent.id;
    if (set.author.kind === 'agent') return set.author.on_behalf_of === c.user.id;
    return set.author.id === c.user.id;
  }

  canView(set: ChangeSet, c: Caller): boolean {
    return c.admin || this.isAuthor(set, c) || this.approvalLevel(c) !== 'none';
  }

  #name(id: string | null | undefined): string | null {
    if (!id) return null;
    return this.host.agents().find((a) => a.id === id)?.name ?? this.host.users().find((u) => u.id === id)?.email ?? null;
  }

  /* ----------------------------------------------------------- budgets */

  today(): string {
    return new Date().toISOString().slice(0, 10);
  }

  usageOf(agentId: string): BudgetUse {
    const day = this.today();
    let u = this.usage.get(agentId);
    if (!u || u.day !== day) {
      u = { day, proposals: 0, tool_calls: 0, proposals_denied: 0, tool_calls_denied: 0 };
      this.usage.set(agentId, u);
    }
    return u;
  }

  resetsAt(): string {
    const d = new Date();
    return new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate() + 1)).toISOString();
  }

  /** Count one use of a budget for an agent; throws the server's 429 when it is spent. */
  consume(agent: Agent, kind: 'proposals' | 'tool_calls'): void {
    const field = kind === 'proposals' ? 'max_runs_per_day' : 'max_tool_calls_per_day';
    const limit = (agent as unknown as Record<string, number | null | undefined>)[field] ?? null;
    const u = this.usageOf(agent.id);
    if (limit !== null && u[kind] >= limit) {
      const denied = kind === 'proposals' ? 'proposals_denied' : 'tool_calls_denied';
      u[denied] += 1;
      if (u[denied] === 1) {
        this.#log(null, { kind: 'agent', id: agent.id, on_behalf_of: agent.owner_user_id }, 'agent.budget_exceeded', '$agents', agent.id, {
          budget: field,
          limit,
          used: u[kind]
        });
      }
      throw new EngineError(429, 'agent_budget_exceeded', `this agent has used its daily budget of ${limit} (${field}); it resets at ${this.resetsAt()}`, {
        budget: field,
        limit,
        used: u[kind],
        resets_at: this.resetsAt(),
        retry_after: 3600
      });
    }
    u[kind] += 1;
  }

  /* ------------------------------------------------------------- plan */

  #collection(name: string): Collection | undefined {
    return this.host.collections().find((c) => c.name === name);
  }

  #plan(c: Caller, ops: ChangeOp[], undo: boolean): ChangeSetPlan {
    // Dry run on a scratch copy of the schema: later operations see earlier ones.
    const scratch = new Map<string, Field[]>(this.host.collections().map((col) => [col.name, [...col.fields]]));
    const plans: OpPlan[] = ops.map((op, seq) => this.#planOne(c, op, seq, scratch, undo));
    const risk = plans.reduce<PlanClass>((r, p) => worst(r, p.class), 'instant');
    const reasons: string[] = [];
    for (const p of plans) {
      if (p.permission.needs_approver) reasons.push(`operation ${p.seq} (${p.summary}) needs an administrator: the author may propose it, the approval of a person who may approve it applies it`);
      if (p.class === 'destructive') reasons.push(`operation ${p.seq} is destructive (${p.summary}): destructive steps always need a person`);
    }
    return {
      base_schema_version: 1,
      risk,
      valid: plans.every((p) => !p.error),
      permitted: plans.every((p) => p.permission.allowed),
      requires_human: reasons.length > 0,
      reasons,
      planned_at: this.host.nowIso(),
      ops: plans
    };
  }

  #planOne(c: Caller, op: ChangeOp, seq: number, scratch: Map<string, Field[]>, undo: boolean): OpPlan {
    const base: OpPlan = {
      seq,
      kind: op.kind,
      summary: '',
      class: 'instant',
      affected_rows: 0,
      permission: { allowed: true },
      reversible: true,
      steps: []
    };
    const p = op as Record<string, unknown>;
    if (op.kind === 'schema') {
      const action = String(p.action);
      base.summary = `${action.replace(/_/g, ' ')}`;
      if (!c.admin) {
        if (c.agent || undo) {
          base.permission = {
            allowed: true,
            needs_approver: true,
            reason: 'schema changes need an administrator: the author is not one, so the approval of a person who may approve this change applies them'
          };
        } else {
          base.permission = { allowed: false, reason: 'schema changes need(s) an administrator' };
        }
      }
      const name = String(p.collection ?? p.name ?? '');
      const fields = scratch.get(name);
      const step = (kind: string, cls: PlanClass, description: string, sql: string): void => {
        base.class = worst(base.class, cls);
        base.steps!.push({ kind, class: cls, description, sql: [sql] });
      };
      switch (action) {
        case 'create_collection': {
          if (scratch.has(name)) base.error = `collection '${name}' already exists`;
          else {
            scratch.set(name, (Array.isArray(p.fields) ? p.fields : []).filter(isObj).map((f) => f as unknown as Field));
            step('create_table', 'instant', `create table c_${name}`, `CREATE TABLE "c_${name}" (...)`);
          }
          break;
        }
        case 'add_field': {
          const f = isObj(p.field) ? p.field : {};
          if (!fields) base.error = `unknown collection '${name}'`;
          else if (fields.some((x) => x.name === f.name)) base.error = `field '${String(f.name)}' already exists in '${name}'`;
          else {
            const required = f.nullable === false && (f.default === undefined || f.default === null);
            base.affected_rows = this.host.items()[name]?.length ?? 0;
            if (required && base.affected_rows > 0) base.error = 'a required field without a default cannot be added to a collection that has items';
            fields.push(f as unknown as Field);
            step('add_column', 'instant', `add column c_${name}.${String(f.name)} (${String(f.type)})`, `ALTER TABLE "c_${name}" ADD COLUMN "${String(f.name)}" ${String(f.type)}`);
          }
          break;
        }
        case 'update_field': {
          const patch = isObj(p.patch) ? p.patch : {};
          const i = fields?.findIndex((x) => x.name === p.field) ?? -1;
          if (!fields || i < 0) base.error = `unknown field '${String(p.field)}'`;
          else {
            base.affected_rows = this.host.items()[name]?.length ?? 0;
            if (typeof patch.type === 'string' && patch.type !== fields[i].type) step('alter_column_type', 'rewrite', `change the type of ${String(p.field)}`, `ALTER TABLE "c_${name}" ALTER COLUMN "${String(p.field)}" TYPE ${patch.type}`);
            else step('set_annotations', 'instant', `change the settings of ${String(p.field)}`, '-- metadata only');
            fields[i] = { ...fields[i], ...(patch as object) } as Field;
          }
          break;
        }
        case 'drop_field': {
          const i = fields?.findIndex((x) => x.name === p.field) ?? -1;
          if (!fields || i < 0) base.error = `unknown field '${String(p.field)}'`;
          else {
            base.affected_rows = this.host.items()[name]?.length ?? 0;
            fields.splice(i, 1);
            step('drop_column', 'destructive', `drop column c_${name}.${String(p.field)}`, `ALTER TABLE "c_${name}" DROP COLUMN "${String(p.field)}"`);
          }
          break;
        }
        case 'drop_collection':
          if (!fields) base.error = `unknown collection '${name}'`;
          else {
            base.affected_rows = this.host.items()[name]?.length ?? 0;
            scratch.delete(name);
            step('drop_table', 'destructive', `drop table c_${name}`, `DROP TABLE "c_${name}"`);
          }
          break;
        default:
          base.error = `unsupported schema action '${action}' in the mock`;
      }
      return base;
    }
    // Item operations: governed by the author's role permissions.
    const collection = String(p.collection ?? '');
    const action = op.kind === 'item_create' ? 'create' : op.kind === 'item_update' ? 'update' : op.kind === 'item_delete' ? 'delete' : 'update';
    base.summary = `${op.kind.replace(/_/g, ' ')} in '${collection}'`;
    base.affected_rows = 1;
    if (op.kind === 'item_delete') base.class = 'destructive';
    if (!c.admin && !this.#mayItem(c, collection, action)) base.permission = { allowed: false, reason: `no ${action} permission on '${collection}'` };
    if (op.kind === 'permission') base.permission = c.admin ? { allowed: true } : { allowed: false, reason: 'permission changes need(s) an administrator' };
    if (op.kind === 'item_restore' && !c.admin) base.permission = { allowed: false, reason: 'restoring a row needs an administrator' };
    return base;
  }

  /** `permissions` of the author's role (the mock keeps them on the role, see `Host.roles`). */
  permissionsOf: (roleId: string) => Array<{ collection: string; action: string }> = () => [];

  #mayItem(c: Caller, collection: string, action: string): boolean {
    if (!c.role) return false;
    return this.permissionsOf(c.role.id).some((p) => p.collection === collection && p.action === action);
  }

  #decide(plan: ChangeSetPlan, c: Caller, undo: boolean): ChangeSetDecision {
    const denied = plan.ops.filter((o) => !o.permission.allowed || o.error);
    if (denied.length) {
      return { outcome: 'refused', reasons: denied.map((o) => `operation ${o.seq} is not permitted or fails: ${o.error ?? o.permission.reason}`) };
    }
    const reasons = plan.reasons ?? [];
    if (reasons.length) return { outcome: 'needs_approval', reasons };
    const level = c.agent?.autonomy_level;
    if (!level || c.credential !== 'agent' || undo) return { outcome: 'needs_approval', reasons: ['a person must approve this change set'] };
    if (level === 'edit' || level === 'publish') return { outcome: 'auto_apply' };
    return { outcome: 'needs_approval', reasons: [`autonomy level '${level}' covers only item writes marked "draft"`] };
  }

  /* ---------------------------------------------------------- propose */

  propose(c: Caller, input: { title: string; reason: string; ops: ChangeOp[] }, undoOf: string | null = null): { set: ChangeSet; plan: ChangeSetPlan; decision: ChangeSetDecision; applied: boolean } {
    if (!Array.isArray(input.ops) || input.ops.length === 0) throw new EngineError(422, 'validation_error', 'a change set needs at least one operation');
    if (c.agent && !undoOf) this.consume(c.agent, 'proposals');
    const plan = this.#plan(c, input.ops, undoOf !== null);
    const decision = this.#decide(plan, c, undoOf !== null);
    const id = this.host.uuid();
    const set: Stored = {
      id,
      title: input.title || 'Untitled change set',
      reason: input.reason ?? '',
      status: decision.outcome === 'refused' ? 'rejected' : 'proposed',
      risk: plan.risk,
      author: c.agent
        ? { kind: 'agent', id: c.agent.id, on_behalf_of: c.user.id, autonomy: c.agent.autonomy_level }
        : { kind: c.credential === 'api_token' ? 'api_token' : 'user', id: c.user.id },
      base_schema_version: 1,
      plan,
      decision,
      created_at: this.host.nowIso(),
      decided_by: null,
      decided_at: decision.outcome === 'refused' ? this.host.nowIso() : null,
      applied_at: null,
      undo_of: undoOf,
      error: decision.outcome === 'refused' ? `refused: ${decision.reasons?.join('; ')}` : null,
      ops: input.ops.map((payload, seq) => ({ seq, kind: payload.kind, class: plan.ops[seq].class, payload, inverse: null })),
      inv: []
    };
    this.sets.unshift(set);
    this.#log(id, this.#actor(c), 'change_set.propose', '$change_sets', id, { status: set.status, risk: plan.risk, decision: decision.outcome });
    if (decision.outcome === 'auto_apply' && c.credential === 'agent') {
      this.#apply(set, c, null);
      return { set: this.#decorate(set, c), plan, decision, applied: true };
    }
    return { set: this.#decorate(set, c), plan, decision, applied: false };
  }

  #actor(c: Caller): ChangeSetActivity['actor'] {
    return c.agent ? { kind: 'agent', id: c.agent.id, on_behalf_of: c.user.id } : { kind: c.credential === 'api_token' ? 'token' : 'user', id: c.user.id };
  }

  #log(setId: string | null, actor: ChangeSetActivity['actor'], action: string, collection: string | null, item: string | null, summary: Record<string, unknown> = {}): void {
    this.activity.push({ id: ++this.#activityId, at: this.host.nowIso(), actor, action, collection, item, summary, setId });
  }

  /* ----------------------------------------------------------- apply */

  #apply(set: Stored, author: Caller, approver: Caller | null): void {
    const inv: ChangeOp[][] = [];
    for (const op of set.ops) inv.push(this.#applyOne(op.payload));
    set.inv = inv;
    set.ops.forEach((o, i) => (o.inverse = inv[i]));
    set.status = 'applied';
    set.applied_at = this.host.nowIso();
    set.decided_at = set.applied_at;
    set.decided_by = approver?.user.id ?? null;
    if (set.ops.some((o) => o.kind === 'schema')) this.host.schemaChanged();
    if (approver) this.#log(set.id, this.#actor(approver), 'change_set.approve', '$change_sets', set.id, { risk: set.risk });
    for (const o of set.ops) {
      if (o.kind === 'schema') this.#log(set.id, this.#actor(author), 'schema.apply', '$schema', String(o.payload.collection ?? o.payload.name ?? ''), { action: o.payload.action });
    }
    this.#log(set.id, this.#actor(author), 'change_set.apply', '$change_sets', set.id, { auto: approver === null, approved_by: approver?.user.id ?? null });
    if (set.undo_of) {
      const original = this.sets.find((s) => s.id === set.undo_of);
      if (original) original.status = 'undone';
    }
  }

  #applyOne(op: ChangeOp): ChangeOp[] {
    const p = op as Record<string, unknown>;
    const cols = this.host.collections();
    if (op.kind === 'item_create') {
      const rows = (this.host.items()[String(p.collection)] ??= []);
      const id = this.host.uuid();
      const now = this.host.nowIso();
      rows.unshift({ id, created_at: now, updated_at: now, ...(isObj(p.data) ? p.data : {}) } as Item);
      return [{ kind: 'item_delete', collection: p.collection, key: id }];
    }
    if (op.kind !== 'schema') return [];
    const name = String(p.collection ?? p.name ?? '');
    const col = cols.find((c) => c.name === name);
    switch (p.action) {
      case 'create_collection': {
        const fields = (Array.isArray(p.fields) ? p.fields : []).filter(isObj).map((f, i) => ({ id: this.host.uuid(), nullable: true, unique: false, default: null, ...f, ...(i < 0 ? {} : {}) }) as unknown as Field);
        cols.push({ id: this.host.uuid(), name, fields });
        this.host.items()[name] = [];
        return [{ kind: 'schema', action: 'drop_collection', collection: name }];
      }
      case 'add_field': {
        const f = isObj(p.field) ? p.field : {};
        col?.fields.push({ id: this.host.uuid(), nullable: true, unique: false, default: null, ...f } as unknown as Field);
        for (const row of this.host.items()[name] ?? []) (row as Record<string, unknown>)[String(f.name)] = f.default ?? null;
        return [{ kind: 'schema', action: 'drop_field', collection: name, field: f.name }];
      }
      case 'drop_field': {
        if (col) col.fields = col.fields.filter((x) => x.name !== p.field);
        for (const row of this.host.items()[name] ?? []) delete (row as Record<string, unknown>)[String(p.field)];
        return [{ kind: 'schema', action: 'add_field', collection: name, field: { name: p.field, type: 'text' } }];
      }
      case 'drop_collection': {
        const i = cols.findIndex((c) => c.name === name);
        if (i >= 0) cols.splice(i, 1);
        delete this.host.items()[name];
        return [{ kind: 'schema', action: 'create_collection', name, fields: [] }];
      }
      case 'update_field': {
        const f = col?.fields.find((x) => x.name === p.field);
        const patch = isObj(p.patch) ? p.patch : {};
        const before: Record<string, unknown> = {};
        if (f) for (const k of Object.keys(patch)) before[k] = (f as unknown as Record<string, unknown>)[k] ?? null;
        if (f) Object.assign(f, patch);
        return [{ kind: 'schema', action: 'update_field', collection: name, field: patch.name ?? p.field, patch: before }];
      }
      default:
        return [];
    }
  }

  /* ----------------------------------------------------- the decisions */

  #checkApproval(set: Stored, c: Caller): void {
    const level = this.approvalLevel(c);
    if (c.agent) throw new EngineError(403, 'forbidden', 'agents cannot approve change sets: a person approves');
    if (level === 'none') throw new EngineError(403, 'forbidden', 'only an administrator or a designated approver can approve change sets');
    if (c.admin) return;
    if (!set.undo_of && this.isAuthor(set, c)) {
      throw new EngineError(403, 'separation_of_duties', 'you cannot approve a change set that you or your agent proposed: another approver must review it');
    }
    if (set.ops.some((o) => o.kind === 'permission')) throw new EngineError(403, 'approval_level_too_low', 'permission changes need an administrator');
    if (!covers(level, set.plan?.risk ?? set.risk)) {
      throw new EngineError(403, 'approval_level_too_low', `your role may approve up to '${level}' change sets; this one is '${set.plan?.risk ?? set.risk}'`);
    }
  }

  approve(id: string, c: Caller): ChangeSet {
    const set = this.#get(id, c);
    if (c.agent || this.approvalLevel(c) === 'none') this.#checkApproval(set, c);
    if (set.status !== 'proposed') throw new EngineError(409, 'invalid_state', `change set is ${set.status}; only a proposed set can be applied`);
    this.#checkApproval(set, c);
    this.#apply(set, this.#authorCaller(set, c), c);
    return this.#decorate(set, c);
  }

  reject(id: string, c: Caller, note: string | null): ChangeSet {
    const set = this.#get(id, c);
    if (!c.admin && !this.isAuthor(set, c) && this.approvalLevel(c) === 'none') {
      throw new EngineError(403, 'forbidden', 'only an administrator, a designated approver or the author can reject a change set');
    }
    if (set.status !== 'proposed') throw new EngineError(409, 'invalid_state', `change set is ${set.status}; only a proposed set can be rejected`);
    set.status = 'rejected';
    set.decided_by = c.user.id;
    set.decided_at = this.host.nowIso();
    set.error = note;
    this.#log(set.id, this.#actor(c), 'change_set.reject', '$change_sets', set.id, { note });
    return this.#decorate(set, c);
  }

  undo(id: string, c: Caller): { set: ChangeSet; applied: boolean } {
    const original = this.#get(id, c);
    const level = this.approvalLevel(c);
    if (!c.admin && !this.isAuthor(original, c) && level === 'none') {
      throw new EngineError(403, 'forbidden', 'only an administrator, a designated approver or the author can undo a change set');
    }
    if (original.status !== 'applied') throw new EngineError(409, 'invalid_state', `change set is ${original.status}; only an applied set can be undone`);
    if (c.agent) this.consume(c.agent, 'proposals');
    const ops = [...original.inv].reverse().flat();
    const { set, plan } = this.propose(c, { title: `Undo: ${original.title}`, reason: `undo of change set ${id}`, ops }, id);
    const stored = this.sets.find((s) => s.id === set.id)!;
    this.#log(original.id, this.#actor(c), 'change_set.undo', '$change_sets', original.id, { undo_set: set.id });
    const person = !c.agent && c.credential === 'session';
    if (person && stored.status === 'proposed' && (c.admin || covers(level, plan.risk))) {
      this.#apply(stored, c, c);
      return { set: this.#decorate(stored, c), applied: true };
    }
    return { set: this.#decorate(stored, c), applied: false };
  }

  #authorCaller(set: Stored, fallback: Caller): Caller {
    const agent = this.host.agents().find((a) => a.id === set.author.id);
    const user = this.host.users().find((u) => u.id === (set.author.on_behalf_of ?? set.author.id)) ?? fallback.user;
    const role = this.host.roles().find((r) => r.id === user.role_id) ?? null;
    return { user, role, admin: role?.admin_access === true && !agent, agent, credential: agent ? 'agent' : 'session' };
  }

  /* ------------------------------------------------------------ reads */

  #get(id: string, c: Caller): Stored {
    const set = this.sets.find((s) => s.id === id);
    if (!set || !this.canView(set, c)) throw new EngineError(404, 'not_found', 'change set not found');
    return set;
  }

  abilities(set: ChangeSet, c: Caller): ChangeSetAbilities {
    const stored = set as Stored;
    const level = this.approvalLevel(c);
    let approve: ChangeSetAbilities['approve'];
    if (set.status !== 'proposed') approve = { allowed: false, code: 'invalid_state', reason: `the change set is ${set.status}` };
    else {
      try {
        this.#checkApproval(stored, c);
        approve = { allowed: true };
      } catch (e) {
        approve = e instanceof EngineError ? { allowed: false, code: e.code, reason: e.message } : { allowed: false, code: 'forbidden' };
      }
    }
    const reject: ChangeSetAbilities['reject'] =
      set.status !== 'proposed'
        ? { allowed: false, code: 'invalid_state', reason: `the change set is ${set.status}` }
        : c.admin || this.isAuthor(set, c) || level !== 'none'
          ? { allowed: true }
          : { allowed: false, code: 'forbidden', reason: 'only an administrator, a designated approver or the author can reject' };
    const undo: ChangeSetAbilities['undo'] =
      set.status !== 'applied'
        ? { allowed: false, code: 'invalid_state', reason: `the change set is ${set.status}` }
        : c.admin || this.isAuthor(set, c) || level !== 'none'
          ? { allowed: true }
          : { allowed: false, code: 'forbidden', reason: 'only an administrator, a designated approver or the author can undo' };
    const undoRisk = (stored.inv ?? []).flat().reduce<PlanClass>((r, op) => worst(r, op.kind === 'item_delete' || (op.kind === 'schema' && (op as Record<string, unknown>).action === 'drop_field') || (op as Record<string, unknown>).action === 'drop_collection' ? 'destructive' : 'instant'), 'instant');
    return { approve, reject, undo, undo_applies_now: undo.allowed && !c.agent && (c.admin || covers(level, undoRisk)) };
  }

  #decorate(set: Stored, c: Caller): ChangeSet {
    const { inv, ...rest } = set;
    void inv;
    const view: ChangeSet = JSON.parse(JSON.stringify(rest));
    view.author_name = this.#name(set.author.id);
    view.on_behalf_of_name = this.#name(set.author.on_behalf_of);
    view.decided_by_name = this.#name(set.decided_by);
    if (!c.admin) {
      view.ops = view.ops.map((o: StoredChangeOp) => ({ ...o, inverse: null, ...(o.inverse ? { inverse_redacted: true } : {}) }));
    }
    view.abilities = this.abilities(set, c);
    return view;
  }

  list(c: Caller, f: { status?: string | null; risk?: string | null; author?: string | null; agent?: string | null; limit?: number }): ChangeSet[] {
    const sees = c.admin || this.approvalLevel(c) !== 'none';
    return this.sets
      .filter((s) => (sees ? true : this.isAuthor(s, c)))
      .filter((s) => !f.status || s.status === f.status)
      .filter((s) => !f.risk || s.risk === f.risk)
      .filter((s) => !f.author || s.author.id === f.author || (s.author.kind === 'agent' && s.author.on_behalf_of === f.author))
      .filter((s) => !f.agent || (s.author.kind === 'agent' && s.author.id === f.agent))
      .slice(0, f.limit ?? 50)
      .map((s) => this.#decorate(s, c));
  }

  get(id: string, c: Caller): ChangeSet {
    return this.#decorate(this.#get(id, c), c);
  }

  trail(id: string, c: Caller): ChangeSetActivity[] {
    this.#get(id, c);
    return this.activity
      .filter((a) => a.setId === id)
      .map(({ setId, ...a }) => {
        void setId;
        return c.admin || !a.action.startsWith('item.') ? a : { ...a, summary: {} };
      });
  }
}
