/** Field types of the Ochna schema. */
export type FieldType =
  | 'string'
  | 'text'
  | 'integer'
  | 'bigint'
  | 'boolean'
  | 'decimal'
  | 'timestamp'
  | 'uuid'
  | 'json';

export interface SchemaField {
  id?: string;
  name: string;
  type: FieldType;
  nullable: boolean;
  unique: boolean;
  /** Constant default; `null` means "no default". */
  default: unknown;
}

export interface SchemaCollection {
  id?: string;
  name: string;
  fields: SchemaField[];
}

/** The `GET /schema` response. */
export interface SchemaSnapshot {
  version: number;
  node_id?: string;
  collections: SchemaCollection[];
}
