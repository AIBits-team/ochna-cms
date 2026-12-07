import { FIELD_TYPES, type CreateCollectionInput, type FieldType } from './api/types';

export interface FieldRow {
  /** Stable key for keyed {#each}; not sent to the server. */
  key: number;
  name: string;
  type: FieldType;
  nullable: boolean;
  unique: boolean;
}

export interface FormErrors {
  name?: string;
  fields?: string;
  /** Per-row errors by row key. */
  rows: Record<number, string>;
}

export const IDENTIFIER = /^[a-z][a-z0-9_]*$/;
export const MAX_IDENTIFIER = 63;

let nextKey = 1;

export function newRow(partial: Partial<Omit<FieldRow, 'key'>> = {}): FieldRow {
  return { key: nextKey++, name: '', type: 'string', nullable: false, unique: false, ...partial };
}

export function identifierError(value: string, what: string): string | undefined {
  if (!value) return `${what} is required`;
  if (value.length > MAX_IDENTIFIER) return `${what} must be at most ${MAX_IDENTIFIER} characters`;
  if (!IDENTIFIER.test(value)) {
    return `${what} must start with a lowercase letter and use only a-z, 0-9 and _`;
  }
  return undefined;
}

export function validateForm(name: string, rows: readonly FieldRow[]): FormErrors {
  const errors: FormErrors = { rows: {} };
  errors.name = identifierError(name, 'Collection name');
  if (rows.length === 0) errors.fields = 'Add at least one field';
  const seen = new Set<string>();
  for (const r of rows) {
    const e = identifierError(r.name, 'Field name');
    if (e) errors.rows[r.key] = e;
    else if (seen.has(r.name)) errors.rows[r.key] = `Duplicate field name "${r.name}"`;
    else if (!(FIELD_TYPES as readonly string[]).includes(r.type)) {
      errors.rows[r.key] = `Unknown type "${r.type}"`;
    }
    seen.add(r.name);
  }
  return errors;
}

export function isValid(errors: FormErrors): boolean {
  return !errors.name && !errors.fields && Object.keys(errors.rows).length === 0;
}

export function toRequest(
  name: string,
  rows: readonly FieldRow[]
): Omit<CreateCollectionInput, 'confirm'> {
  return {
    name: name.trim(),
    fields: rows.map((r) => ({
      name: r.name.trim(),
      type: r.type,
      nullable: r.nullable,
      unique: r.unique
    }))
  };
}
