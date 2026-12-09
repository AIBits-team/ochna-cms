/** Wire types for the Ochna backend (phase 0 schema contract + phase 1 REST). */

export const FIELD_TYPES = [
  'string',
  'text',
  'integer',
  'bigint',
  'boolean',
  'decimal',
  'timestamp',
  'uuid',
  'json'
] as const;

export type FieldType = (typeof FIELD_TYPES)[number];

export const PLAN_CLASSES = ['instant', 'rewrite', 'destructive'] as const;

/** How disruptive a migration step is. */
export type PlanClass = (typeof PLAN_CLASSES)[number];

export interface Field {
  /** Stable identity that survives renames (phase 0 doc). Absent in older servers. */
  id?: string;
  name: string;
  type: FieldType;
  nullable: boolean;
  unique: boolean;
  default: unknown | null;
  /** What the field means (optional, plain text). */
  description?: string;
  /** Guidance for AI agents (optional, plain text). */
  agent_hint?: string;
}

export type WorkflowMode = 'none' | 'draft_publish';
export const WORKFLOW_FIELDS = ['status', 'published_at', 'publish_at', 'unpublish_at'] as const;

export function isWorkflowField(name: string): boolean {
  return WORKFLOW_FIELDS.some((field) => field === name);
}

export interface Collection {
  id?: string;
  name: string;
  /** What the collection holds (optional, plain text). */
  description?: string;
  /** Guidance for AI agents (optional, plain text). */
  agent_hint?: string;
  /** How the items are stored: a table per collection (`typed`, the default) or flex (EAV, ADR-008). */
  mode?: 'typed' | 'flex';
  workflow?: WorkflowMode;
  /** Flex collections only: define unknown fields from written values. */
  infer_attributes?: boolean;
  /** Flex collections only: most attributes (declared and inferred). */
  max_attributes?: number;
  fields: Field[];
}

export interface Schema {
  version: number;
  node_id: string;
  collections: Collection[];
}

export interface Health {
  status: 'ok';
}

/** A field as sent to the backend; flags are optional there. */
export interface FieldInput {
  name: string;
  type: FieldType;
  nullable?: boolean;
  unique?: boolean;
  default?: unknown | null;
  description?: string | null;
  agent_hint?: string | null;
}

/** Partial field change for PATCH /schema/collections/{c}/fields/{f}. */
export type FieldPatch = Partial<FieldInput>;

export interface CreateCollectionInput {
  workflow?: WorkflowMode;
  name: string;
  description?: string;
  agent_hint?: string;
  fields: FieldInput[];
  confirm?: boolean;
}

/** One migration operation, normalised from the server's `operations[]`. */
export interface PlanStep {
  op: string;
  /** Human description, when the server sends one. */
  description?: string;
  /** All statements of the operation, joined with newlines. */
  sql: string;
  class: PlanClass;
}

/** Normalised "change response" of every mutating schema endpoint. */
export interface PlanResponse {
  version: number;
  plan: PlanStep[];
  applied?: boolean;
  dryRun?: boolean;
  confirmationRequired?: boolean;
}

/* ---------------------------------------------------------------- auth */

export interface TokenPair {
  access_token: string;
  refresh_token: string;
  expires_in: number;
}

export interface RoleRef {
  id: string;
  name: string;
}

/** The highest risk class of change set a person may approve (ADR-015). Administrators: `destructive`. */
export const APPROVAL_LEVELS = ['none', 'instant', 'rewrite', 'destructive'] as const;
export type ApprovalLevel = (typeof APPROVAL_LEVELS)[number];

export interface CurrentUser {
  id: string;
  email: string;
  first_name: string | null;
  last_name: string | null;
  role: RoleRef | null;
  admin: boolean;
  app_access: boolean;
  /** What the caller may approve; absent on servers before ADR-015. */
  approve_change_sets?: ApprovalLevel;
}

/* --------------------------------------------------------------- items */

/** An item: user fields plus the read-only system fields. */
export interface Item {
  id: string;
  created_at: string;
  updated_at: string;
  [field: string]: unknown;
}

export type Filter = Record<string, unknown>;

export interface ListOptions {
  fields?: string[];
  filter?: Filter | null;
  /** Field names, `-` prefix for descending. */
  sort?: string[];
  limit?: number;
  offset?: number;
  /** Ask for meta.total_count. Default true. */
  totalCount?: boolean;
}

export interface ListResult<T = Item> {
  data: T[];
  /** Number of items matching the filter, ignoring limit/offset. */
  total: number | null;
}

/* ------------------------------------------------------ administration */

export interface Role {
  id: string;
  name: string;
  description: string | null;
  admin_access: boolean;
  app_access: boolean;
  /** Built-in roles (Administrator, Public) cannot be deleted. */
  is_system?: boolean;
  /** Highest risk class of change set holders may approve (ADR-015). */
  approve_change_sets?: ApprovalLevel;
  created_at?: string;
  updated_at?: string;
}

export type RoleInput = Partial<
  Pick<Role, 'name' | 'description' | 'admin_access' | 'app_access' | 'approve_change_sets'>
>;

export const PERMISSION_ACTIONS = ['create', 'read', 'update', 'delete', 'publish'] as const;
export type PermissionAction = (typeof PERMISSION_ACTIONS)[number];

export interface Permission {
  collection: string;
  action: PermissionAction;
  /** Field allow-list; null means all fields, [] none. */
  fields: string[] | null;
  /** Row filter (same language as the items filter). */
  filter: Filter | null;
  /** Validation filter evaluated against every written row. */
  validation: Filter | null;
  /** Values forced on create and update. */
  presets: Record<string, unknown> | null;
}

/** The Public role is addressed with this literal id. */
export const PUBLIC_ROLE_ID = 'public';

export type UserStatus = 'active' | 'suspended' | 'invited';

export interface User {
  id: string;
  email: string;
  first_name: string | null;
  last_name: string | null;
  status: UserStatus | (string & {});
  role_id: string | null;
  created_at?: string;
  updated_at?: string;
  last_login_at?: string | null;
}

export interface UserInput {
  email?: string;
  password?: string;
  first_name?: string | null;
  last_name?: string | null;
  status?: 'active' | 'suspended';
  role_id?: string | null;
}

export interface ApiToken {
  id: string;
  user_id: string;
  name: string;
  /** First characters of the secret, to recognise a token in a list. */
  prefix: string;
  created_at: string;
  expires_at: string | null;
  last_used_at: string | null;
  revoked_at: string | null;
}

/** Response of POST /tokens: the token plus its secret, which is never shown again. */
export interface CreatedToken extends ApiToken {
  token: string;
}

export interface TokenInput {
  name: string;
  user_id?: string;
  expires_at?: string;
}

/* ------------------------------------------------------------------ agents (ADR-010) */

export const AUTONOMY_LEVELS = ['suggest', 'draft', 'edit', 'publish'] as const;

/** How much an agent may do on its own (ordered: suggest < draft < edit < publish). */
export type AutonomyLevel = (typeof AUTONOMY_LEVELS)[number];

export type AgentStatus = 'active' | 'paused';

export interface Agent {
  id: string;
  name: string;
  description: string;
  owner_user_id: string;
  status: AgentStatus;
  autonomy_level: AutonomyLevel;
  /** Role whose permissions cap the agent; null = the owner's role only. */
  cap_role_id: string | null;
  /** Change set proposals per UTC day (enforced). */
  max_runs_per_day: number | null;
  /** Stored only: Ochna cannot see model tokens. */
  max_tokens_per_day: number | null;
  /** MCP tool calls per UTC day (enforced). */
  max_tool_calls_per_day?: number | null;
  /** Today's counters (UTC day). */
  usage?: AgentUsage;
  created_at: string;
  updated_at: string;
}

export interface AgentUsage {
  day: string;
  resets_at: string;
  proposals: number;
  tool_calls: number;
  proposals_denied: number;
  tool_calls_denied: number;
}

export interface AgentInput {
  name?: string;
  description?: string;
  owner_user_id?: string;
  autonomy_level?: AutonomyLevel;
  cap_role_id?: string | null;
  max_runs_per_day?: number | null;
  max_tokens_per_day?: number | null;
  max_tool_calls_per_day?: number | null;
}

export interface AgentToken {
  id: string;
  agent_id: string;
  name: string;
  prefix: string;
  created_at: string;
  expires_at: string | null;
  last_used_at: string | null;
  revoked_at: string | null;
}

/** Response of POST /agents/{id}/tokens: the secret is never shown again. */
export interface CreatedAgentToken extends AgentToken {
  token: string;
}

/* ------------------------------------------------------- change sets (ADR-012, ADR-015) */

export type ChangeSetStatus = 'proposed' | 'approved' | 'applied' | 'rejected' | 'failed' | 'undone' | 'superseded';

export interface ChangeSetAuthor {
  kind: 'user' | 'api_token' | 'agent';
  id: string;
  on_behalf_of?: string | null;
  autonomy?: AutonomyLevel | null;
}

/** One operation of a change set, as the author sent it (`docs/change-sets.md#operations`). */
export type ChangeOp = { kind: string; [key: string]: unknown };

export interface StoredChangeOp {
  seq: number;
  kind: string;
  class: PlanClass;
  payload: ChangeOp;
  /** Null for non-administrators (redacted) or before apply. */
  inverse: ChangeOp[] | null;
  inverse_redacted?: boolean;
}

export interface PlanStepPreview {
  kind: string;
  class: PlanClass;
  description: string;
  sql?: string[];
}

export interface OpPlan {
  seq: number;
  kind: string;
  summary: string;
  class: PlanClass;
  affected_rows: number;
  permission: { allowed: boolean; reason?: string; needs_approver?: boolean };
  error?: string;
  warnings?: string[];
  reversible: boolean;
  steps?: PlanStepPreview[];
}

export interface ChangeSetPlan {
  base_schema_version: number;
  risk: PlanClass;
  valid: boolean;
  permitted: boolean;
  requires_human: boolean;
  reasons?: string[];
  planned_at: string;
  ops: OpPlan[];
}

export interface ChangeSetDecision {
  outcome: 'auto_apply' | 'needs_approval' | 'refused';
  reasons?: string[];
}

export interface Ability {
  allowed: boolean;
  /** Why not: `forbidden`, `approval_level_too_low`, `separation_of_duties`, `invalid_state`, `not_reversible`. */
  code?: string;
  reason?: string;
}

/** What the signed-in person may do with a change set right now (computed by the server). */
export interface ChangeSetAbilities {
  approve: Ability;
  reject: Ability;
  undo: Ability;
  /** An undo would be applied at once rather than left proposed. */
  undo_applies_now: boolean;
}

export interface ChangeSet {
  id: string;
  title: string;
  reason: string;
  status: ChangeSetStatus;
  risk: PlanClass;
  author: ChangeSetAuthor;
  /** An agent's name or a user's email. */
  author_name?: string | null;
  on_behalf_of_name?: string | null;
  decided_by?: string | null;
  decided_by_name?: string | null;
  base_schema_version: number;
  plan: ChangeSetPlan | null;
  decision: ChangeSetDecision | null;
  created_at: string;
  decided_at: string | null;
  applied_at: string | null;
  undo_of: string | null;
  error: string | null;
  ops: StoredChangeOp[];
  abilities?: ChangeSetAbilities;
}

export interface ChangeSetFilter {
  status?: ChangeSetStatus;
  risk?: PlanClass;
  /** The person who asked: authored it or one of their agents did. */
  author?: string;
  agent?: string;
  limit?: number;
  offset?: number;
}

/** Answer of an undo request. `applied` is true when it ran at once. */
export interface UndoResult {
  change_set: ChangeSet;
  applied: boolean;
}

/** One entry of a change set's activity trail (`GET /change-sets/{id}/activity`). */
export interface ChangeSetActivity {
  id: number;
  at: string;
  actor: { kind: string; id?: string; on_behalf_of?: string | null };
  action: string;
  collection: string | null;
  item: string | null;
  summary: Record<string, unknown>;
}
