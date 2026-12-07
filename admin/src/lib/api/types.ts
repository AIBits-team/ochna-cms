/** Wire types for the Ochna backend (phase 0 contract). */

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
  name: string;
  type: FieldType;
  nullable: boolean;
  unique: boolean;
  default: unknown | null;
}

export interface Collection {
  name: string;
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
}

export interface CreateCollectionInput {
  name: string;
  fields: FieldInput[];
  confirm?: boolean;
}

export interface PlanStep {
  op: string;
  sql: string;
  class: PlanClass;
}

export interface PlanResponse {
  version: number;
  plan: PlanStep[];
}
