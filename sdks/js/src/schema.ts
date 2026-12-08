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

/** How a collection stores its items: a table per collection, or flex (entity-attribute-value). */
export type CollectionMode = 'typed' | 'flex';

export interface SchemaCollection {
  id?: string;
  name: string;
  /** Storage mode; absent in schemas from before modes existed, which means `typed`. */
  mode?: CollectionMode;
  fields: SchemaField[];
}

/** The `GET /schema` response. */
export interface SchemaSnapshot {
  version: number;
  node_id?: string;
  collections: SchemaCollection[];
}
