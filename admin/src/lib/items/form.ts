/**
 * Item form generation and validation, driven by the collection's field metadata.
 *
 * The form works on raw input values (strings, plus booleans for checkboxes) so
 * what the user typed is never rewritten; `toPayload` turns them into JSON.
 */
import { ApiError } from '../api/errors';
import { isWorkflowField, type Collection, type FieldType } from '../api/types';
import { isoToLocalInput, localInputToIso } from '../datetime';

export type InputKind = 'text' | 'textarea' | 'number' | 'decimal' | 'checkbox' | 'tristate' | 'datetime' | 'uuid' | 'json';

export interface FormField {
  name: string;
  type: FieldType;
  kind: InputKind;
  nullable: boolean;
  /** Must be provided: not nullable and no default. */
  required: boolean;
  unique: boolean;
  default: unknown;
  hasDefault: boolean;
}

/** Raw value of one input: text, or boolean for a plain checkbox. */
export type RawValue = string | boolean;
export type RawValues = Record<string, RawValue>;

const KIND: Record<FieldType, InputKind> = {
  string: 'text',
  text: 'textarea',
  integer: 'number',
  bigint: 'number',
  decimal: 'decimal',
  boolean: 'checkbox',
  timestamp: 'datetime',
  uuid: 'uuid',
  json: 'json'
};

export function buildFormFields(collection: Collection): FormField[] {
  const fields = collection.workflow === 'draft_publish'
    ? collection.fields.filter((f) => !isWorkflowField(f.name))
    : collection.fields;
  return fields.map((f) => {
    const hasDefault = f.default !== null && f.default !== undefined;
    return {
      name: f.name,
      type: f.type,
      // A nullable boolean needs a third state (unset), so it cannot be a checkbox.
      kind: f.type === 'boolean' && f.nullable ? 'tristate' : KIND[f.type],
      nullable: f.nullable,
      required: !f.nullable && !hasDefault,
      unique: f.unique,
      default: f.default ?? null,
      hasDefault
    };
  });
}

/** Text shown in an input for a JSON value. */
export function toRaw(field: FormField, value: unknown): RawValue {
  if (value === null || value === undefined) return field.kind === 'checkbox' ? false : '';
  switch (field.kind) {
    case 'checkbox':
      return value === true;
    case 'tristate':
      return value === true ? 'true' : value === false ? 'false' : '';
    case 'datetime':
      return typeof value === 'string' ? isoToLocalInput(value) : '';
    case 'json':
      return JSON.stringify(value, null, 2);
    default:
      return String(value);
  }
}

/** Starting values for a new item (defaults prefilled) or an existing one. */
export function initialValues(fields: readonly FormField[], item?: Record<string, unknown> | null): RawValues {
  const out: RawValues = {};
  for (const f of fields) {
    out[f.name] = item ? toRaw(f, item[f.name]) : toRaw(f, f.hasDefault ? f.default : null);
  }
  return out;
}

const INT = /^[+-]?\d+$/;
const DECIMAL = /^[+-]?(\d+(\.\d*)?|\.\d+)$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const I32 = [-2147483648n, 2147483647n] as const;
const I64 = [-9223372036854775808n, 9223372036854775807n] as const;

/** Is the raw value "nothing entered"? */
export function isBlank(f: FormField, raw: RawValue | undefined): boolean {
  if (f.kind === 'checkbox') return false;
  return raw === undefined || (typeof raw === 'string' && raw.trim() === '');
}

/**
 * The server accepts bigint only as a JSON number (a string is `invalid_value`), but a JS number cannot hold
 * more than 53 bits. `JSON.rawJSON` (Chrome 114+, Firefox 135+, Safari 18.4+, Node 21+) emits the digits as
 * they are; without it the string is sent and the server's error is shown on the field.
 */
export function bigIntLiteral(digits: string): unknown {
  const raw = (JSON as unknown as { rawJSON?: (text: string) => unknown }).rawJSON;
  return typeof raw === 'function' ? raw(digits) : digits;
}

type Converted = { ok: true; value: unknown } | { ok: false; error: string };

/** Convert one non-blank raw value; reports what is wrong with it. */
export function convertValue(f: FormField, raw: RawValue): Converted {
  const text = typeof raw === 'string' ? raw : String(raw);
  switch (f.type) {
    case 'string':
      return text.length > 255
        ? { ok: false, error: `At most 255 characters (now ${text.length})` }
        : { ok: true, value: text };
    case 'text':
      return { ok: true, value: text };
    case 'integer':
    case 'bigint': {
      const t = text.trim();
      if (!INT.test(t)) return { ok: false, error: 'Enter a whole number' };
      const n = BigInt(t);
      const [lo, hi] = f.type === 'integer' ? I32 : I64;
      if (n < lo || n > hi) return { ok: false, error: `Must be between ${lo} and ${hi}` };
      return { ok: true, value: Number.isSafeInteger(Number(n)) ? Number(n) : bigIntLiteral(n.toString()) };
    }
    case 'decimal': {
      const t = text.trim();
      if (!DECIMAL.test(t)) return { ok: false, error: 'Enter a number, e.g. 9.90' };
      // Sent as a string so no precision is lost.
      const clean = t.replace(/^\+/, '').replace(/^(-?)\./, '$10.').replace(/\.$/, '');
      return { ok: true, value: clean };
    }
    case 'boolean':
      if (typeof raw === 'boolean') return { ok: true, value: raw };
      return text === 'true' || text === 'false'
        ? { ok: true, value: text === 'true' }
        : { ok: false, error: 'Choose true or false' };
    case 'timestamp': {
      const iso = localInputToIso(text.trim());
      return iso ? { ok: true, value: iso } : { ok: false, error: 'Enter a valid date and time' };
    }
    case 'uuid':
      return UUID.test(text.trim()) ? { ok: true, value: text.trim() } : { ok: false, error: 'Enter a UUID, e.g. 123e4567-e89b-12d3-a456-426614174000' };
    case 'json':
      try {
        const v: unknown = JSON.parse(text);
        return v === null && !f.nullable
          ? { ok: false, error: 'null is not allowed for this field' }
          : { ok: true, value: v };
      } catch (e) {
        return { ok: false, error: `Invalid JSON: ${e instanceof Error ? e.message : String(e)}` };
      }
  }
}

export type FieldErrors = Record<string, string>;

/** Client-side validation of all fields. */
export function validateValues(fields: readonly FormField[], values: RawValues): FieldErrors {
  const errors: FieldErrors = {};
  for (const f of fields) {
    const raw = values[f.name];
    if (isBlank(f, raw)) {
      if (f.required) errors[f.name] = 'This field is required';
      continue;
    }
    const c = convertValue(f, raw);
    if (!c.ok) errors[f.name] = c.error;
  }
  return errors;
}

function sameJson(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Build the request body. Assumes `validateValues` passed.
 *  - create: blank optional fields are left out so server defaults apply.
 *  - update: only fields that differ from `original` are sent; a cleared nullable field becomes null.
 */
export function toPayload(
  fields: readonly FormField[],
  values: RawValues,
  mode: 'create' | 'update',
  original?: Record<string, unknown> | null
): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const f of fields) {
    const raw = values[f.name];
    let value: unknown;
    if (isBlank(f, raw)) {
      if (mode === 'create') continue;
      value = null;
    } else {
      const c = convertValue(f, raw);
      if (!c.ok) continue;
      value = c.value;
    }
    if (mode === 'update') {
      const before = original?.[f.name] ?? null;
      if (sameJson(normalizeForCompare(f, before), normalizeForCompare(f, value))) continue;
    }
    out[f.name] = value;
  }
  return out;
}

/** Server and client may render the same value differently (decimal as number vs string, timestamps). */
function normalizeForCompare(f: FormField, v: unknown): unknown {
  if (v === null || v === undefined) return null;
  if (f.type === 'decimal') return Number(v);
  if (f.type === 'bigint' || f.type === 'integer') {
    // `v` may be a JSON.rawJSON object (see bigIntLiteral): compare the digits, not rounded numbers.
    const digits = typeof v === 'object' ? JSON.stringify(v) : String(v);
    return /^[+-]?\d+$/.test(digits) ? BigInt(digits).toString() : Number(v);
  }
  if (f.type === 'timestamp' && typeof v === 'string') {
    const t = Date.parse(v);
    return Number.isNaN(t) ? v : t;
  }
  return v;
}

/** Has anything changed compared to the initial raw values? */
export function isDirty(initial: RawValues, current: RawValues): boolean {
  return Object.keys(current).some((k) => current[k] !== initial[k]);
}

/* ------------------------------------------------- server error mapping */

export interface MappedErrors {
  /** Messages for fields that exist in the form. */
  fields: FieldErrors;
  /** Everything that could not be tied to a field. */
  general: string[];
}

/**
 * Tie an API error to form fields. The server names the field in `details.field`
 * (`invalid_value`, `field_not_allowed`); `missing_field` and `unknown_field` only
 * quote it in the message (`field 'title' is required`); a unique violation
 * (`conflict`) carries the constraint name (`c_article_slug_key`).
 */
export function mapServerErrors(err: unknown, formFields: readonly Pick<FormField, 'name'>[]): MappedErrors {
  const names = formFields.map((f) => f.name);
  const result: MappedErrors = { fields: {}, general: [] };
  if (!(err instanceof Error)) {
    result.general.push(String(err));
    return result;
  }
  const generic = () => result.general.push(err.message);
  if (!(err instanceof ApiError)) {
    generic();
    return result;
  }

  const details = typeof err.details === 'object' && err.details !== null ? (err.details as Record<string, unknown>) : {};
  let field: string | undefined;
  let message = err.message;

  if (typeof details.field === 'string') {
    field = details.field;
  } else if (err.code === 'missing_field' || err.code === 'unknown_field') {
    field = /field '([^']+)'/.exec(err.message)?.[1];
  } else if (err.code === 'conflict' && typeof details.constraint === 'string') {
    const constraint = details.constraint;
    field = [...names]
      .sort((a, b) => b.length - a.length)
      .find((n) => constraint.includes(`_${n}_`) || constraint.endsWith(`_${n}`));
    message = 'This value is already in use; it must be unique.';
  }

  if (field && names.includes(field)) result.fields[field] = message;
  else generic();
  return result;
}
