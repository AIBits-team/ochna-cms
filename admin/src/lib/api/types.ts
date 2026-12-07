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

export interface Collection {
  id?: string;
  name: string;
  /** What the collection holds (optional, plain text). */
  description?: string;
  /** Guidance for AI agents (optional, plain text). */
  agent_hint?: string;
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

export interface CurrentUser {
  id: string;
  email: string;
  first_name: string | null;
  last_name: string | null;
  role: RoleRef | null;
  admin: boolean;
  app_access: boolean;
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
  created_at?: string;
  updated_at?: string;
}

export type RoleInput = Partial<Pick<Role, 'name' | 'description' | 'admin_access' | 'app_access'>>;

export const PERMISSION_ACTIONS = ['create', 'read', 'update', 'delete'] as const;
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
  max_runs_per_day: number | null;
  max_tokens_per_day: number | null;
  created_at: string;
  updated_at: string;
}

export interface AgentInput {
  name?: string;
  description?: string;
  owner_user_id?: string;
  autonomy_level?: AutonomyLevel;
  cap_role_id?: string | null;
  max_runs_per_day?: number | null;
  max_tokens_per_day?: number | null;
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
