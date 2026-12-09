import { FIELD_TYPES, isWorkflowField, type CreateCollectionInput, type FieldInput, type FieldType } from './api/types';

export interface FieldRow {
  /** Stable key for keyed {#each}; not sent to the server. */
  key: number;
  name: string;
  type: FieldType;
  nullable: boolean;
  unique: boolean;
  /** Optional plain-text annotations. */
  description: string;
  agent_hint: string;
}

/** Collection-level annotations of the form. */
export interface CollectionNotes {
  description: string;
  agent_hint: string;
}

/** Longest annotation the server accepts, in characters. */
export const MAX_ANNOTATION = 2000;

export interface FormErrors {
  name?: string;
  fields?: string;
  /** Collection description / agent hint problems. */
  notes?: string;
  /** Per-row errors by row key. */
  rows: Record<number, string>;
}

export const IDENTIFIER = /^[a-z][a-z0-9_]*$/;
export const MAX_IDENTIFIER = 63;

let nextKey = 1;

export function newRow(partial: Partial<Omit<FieldRow, 'key'>> = {}): FieldRow {
  return {
    key: nextKey++,
    name: '',
    type: 'string',
    nullable: false,
    unique: false,
    description: '',
    agent_hint: '',
    ...partial
  };
}

export function identifierError(value: string, what: string): string | undefined {
  if (!value) return `${what} is required`;
  if (value.length > MAX_IDENTIFIER) return `${what} must be at most ${MAX_IDENTIFIER} characters`;
  if (!IDENTIFIER.test(value)) {
    return `${what} must start with a lowercase letter and use only a-z, 0-9 and _`;
  }
  return undefined;
}

function annotationError(value: string, what: string): string | undefined {
  return [...value.trim()].length > MAX_ANNOTATION
    ? `${what} must be at most ${MAX_ANNOTATION} characters`
    : undefined;
}

export function validateForm(
  name: string,
  rows: readonly FieldRow[],
  notes: CollectionNotes = { description: '', agent_hint: '' },
  enableWorkflow = false
): FormErrors {
  const errors: FormErrors = { rows: {} };
  errors.name = identifierError(name, 'Collection name');
  errors.notes =
    annotationError(notes.description, 'Description') ?? annotationError(notes.agent_hint, 'Agent hint');
  if (rows.length === 0) errors.fields = 'Add at least one field';
  const seen = new Set<string>();
  for (const r of rows) {
    const e = identifierError(r.name, 'Field name');
    if (e) errors.rows[r.key] = e;
    else if (enableWorkflow && isWorkflowField(r.name)) errors.rows[r.key] = `The draft/publish workflow manages "${r.name}". Choose another name.`;
    else if (seen.has(r.name)) errors.rows[r.key] = `Duplicate field name "${r.name}"`;
    else if (!(FIELD_TYPES as readonly string[]).includes(r.type)) {
      errors.rows[r.key] = `Unknown type "${r.type}"`;
    } else {
      const n =
        annotationError(r.description, 'Description') ?? annotationError(r.agent_hint, 'Agent hint');
      if (n) errors.rows[r.key] = n;
    }
    seen.add(r.name);
  }
  return errors;
}

export function isValid(errors: FormErrors): boolean {
  return !errors.name && !errors.fields && !errors.notes && Object.keys(errors.rows).length === 0;
}

export function toRequest(
  name: string,
  rows: readonly FieldRow[],
  notes: CollectionNotes = { description: '', agent_hint: '' },
  enableWorkflow = false
): Omit<CreateCollectionInput, 'confirm'> {
  const req: Omit<CreateCollectionInput, 'confirm'> = {
    name: name.trim(),
    fields: rows.map((r) => {
      const f: FieldInput = {
        name: r.name.trim(),
        type: r.type,
        nullable: r.nullable,
        unique: r.unique
      };
      // Annotations are optional: only sent when filled in.
      if (r.description.trim()) f.description = r.description.trim();
      if (r.agent_hint.trim()) f.agent_hint = r.agent_hint.trim();
      return f;
    })
  };
  if (enableWorkflow) req.workflow = 'draft_publish';
  if (notes.description.trim()) req.description = notes.description.trim();
  if (notes.agent_hint.trim()) req.agent_hint = notes.agent_hint.trim();
  return req;
}
