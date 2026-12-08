/**
 * Plain-language descriptions of change sets, derived from the operations and the plan the server
 * stored (`docs/change-sets.md`). Pure functions: no I/O, so they are unit tested and the review screen
 * can show "what will change" in words a person who is not a developer understands.
 */
import type {
  ChangeOp,
  ChangeSet,
  ChangeSetStatus,
  OpPlan,
  PlanClass,
  PlanStep,
  StoredChangeOp
} from '../api/types';
import { classMeta } from '../plan';

const FIELD_TYPE_WORDS: Record<string, string> = {
  string: 'short text',
  text: 'long text',
  integer: 'whole number',
  bigint: 'large whole number',
  boolean: 'yes/no',
  decimal: 'decimal number',
  timestamp: 'date and time',
  uuid: 'identifier',
  json: 'structured data'
};

/** A field type in everyday words (`text` -> "long text"). Unknown types are shown as they are. */
export function typeWords(type: unknown): string {
  return typeof type === 'string' ? (FIELD_TYPE_WORDS[type] ?? type) : 'unknown type';
}

const q = (name: unknown) => `"${String(name ?? '?')}"`;

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);

/** A value for a sentence: strings quoted and cut, everything else as JSON. */
export function shortValue(v: unknown, max = 60): string {
  if (v === null || v === undefined) return 'empty';
  const text = typeof v === 'string' ? JSON.stringify(v) : JSON.stringify(v);
  const out = text ?? String(v);
  return out.length > max ? `${out.slice(0, max - 1)}…` : out;
}

function fieldTraits(f: Record<string, unknown>): string[] {
  const traits: string[] = [];
  traits.push(f.nullable === false ? 'required' : 'optional');
  if (f.unique === true) traits.push('every value must be different');
  if (f.default !== undefined && f.default !== null) traits.push(`starts as ${shortValue(f.default)}`);
  return traits;
}

function fieldLine(f: unknown): string {
  if (!isObj(f)) return 'a field';
  return `${q(f.name)} (${typeWords(f.type)}, ${fieldTraits(f).join(', ')})`;
}

function dataLine(data: unknown, max = 5): string {
  if (!isObj(data)) return 'no values';
  const entries = Object.entries(data);
  if (entries.length === 0) return 'no values';
  const shown = entries.slice(0, max).map(([k, v]) => `${k} = ${shortValue(v)}`);
  const more = entries.length > max ? ` and ${entries.length - max} more` : '';
  return shown.join(', ') + more;
}

export interface OpSummary {
  /** One sentence: what will change. */
  headline: string;
  /** Extra lines (fields, values, consequences). */
  details: string[];
  /** Risk class of this operation (the planner's, or a static fallback). */
  class: PlanClass;
  /** Rows touched (items written, or rows of the table a schema change passes over). */
  affectedRows: number | null;
  /** Problems found in the dry run (denied, failed). */
  problems: string[];
  warnings: string[];
  reversible: boolean | null;
}

function schemaSummary(p: Record<string, unknown>): { headline: string; details: string[] } {
  const action = String(p.action ?? '');
  const fieldPatch = isObj(p.patch) ? p.patch : {};
  switch (action) {
    case 'create_collection': {
      const fields = Array.isArray(p.fields) ? p.fields : [];
      return {
        headline: `Create a new collection ${q(p.name)}`,
        details: fields.length
          ? [`With ${fields.length === 1 ? 'one field' : `${fields.length} fields`}:`, ...fields.map(fieldLine)]
          : ['Without any fields yet.']
      };
    }
    case 'add_field': {
      const f = isObj(p.field) ? p.field : {};
      const optional = f.nullable !== false;
      return {
        headline: `Add a ${typeWords(f.type)} field ${q(f.name)} to ${q(p.collection)}`,
        details: [
          optional
            ? 'The field is optional: existing items keep working and simply have no value in it.'
            : f.default !== undefined && f.default !== null
              ? `The field is required; existing items get the value ${shortValue(f.default)}.`
              : 'The field is required, so it can only be added if the collection is empty.',
          ...(f.unique === true ? ['Every item must have a different value in it.'] : [])
        ]
      };
    }
    case 'update_field': {
      const parts: string[] = [];
      if (typeof fieldPatch.name === 'string') parts.push(`rename it to ${q(fieldPatch.name)}`);
      if (typeof fieldPatch.type === 'string') parts.push(`change its type to ${typeWords(fieldPatch.type)}`);
      if (typeof fieldPatch.nullable === 'boolean')
        parts.push(fieldPatch.nullable ? 'make it optional' : 'make it required');
      if (typeof fieldPatch.unique === 'boolean')
        parts.push(fieldPatch.unique ? 'require different values' : 'allow repeated values');
      if ('default' in fieldPatch) parts.push(fieldPatch.default === null ? 'remove its default value' : `set its default to ${shortValue(fieldPatch.default)}`);
      if ('description' in fieldPatch) parts.push('change its description');
      if ('agent_hint' in fieldPatch) parts.push('change the hint for AI agents');
      return {
        headline: `Change the field ${q(p.field)} of ${q(p.collection)}`,
        details: [parts.length ? `${parts[0][0].toUpperCase()}${parts[0].slice(1)}${parts.length > 1 ? `, ${parts.slice(1).join(', ')}` : ''}.` : 'No visible change.']
      };
    }
    case 'drop_field':
      return {
        headline: `Remove the field ${q(p.field)} from ${q(p.collection)}`,
        details: ['Everything stored in this field is deleted from every item.']
      };
    case 'drop_collection':
      return {
        headline: `Delete the collection ${q(p.collection)}`,
        details: ['The collection and every item in it are deleted.']
      };
    case 'update_collection': {
      const patch = fieldPatch;
      const what = [
        'description' in patch ? 'its description' : null,
        'agent_hint' in patch ? 'the hint for AI agents' : null
      ].filter(Boolean);
      return {
        headline: `Update the notes of ${q(p.collection)}`,
        details: [what.length ? `Changes ${what.join(' and ')}. No data is touched.` : 'No data is touched.']
      };
    }
    default:
      return { headline: `Change the data model (${action || 'unknown action'})`, details: [] };
  }
}

/** What one operation will do, in words. `plan` (the dry run's verdict for it) adds the numbers and problems. */
export function summarizeOp(op: StoredChangeOp | { payload: ChangeOp; class?: PlanClass }, plan?: OpPlan): OpSummary {
  const p = op.payload as Record<string, unknown>;
  let headline: string;
  let details: string[] = [];
  switch (p.kind) {
    case 'schema': {
      ({ headline, details } = schemaSummary(p));
      break;
    }
    case 'item_create':
      headline = `Create an item in ${q(p.collection)}`;
      details = [`Values: ${dataLine(p.data)}.`];
      break;
    case 'item_update':
      headline = `Edit an item of ${q(p.collection)}`;
      details = [`Sets ${dataLine(p.data)}.`];
      break;
    case 'item_delete':
      headline = `Delete an item of ${q(p.collection)}`;
      details = ['The item is deleted. It can be restored by undoing this change.'];
      break;
    case 'item_restore':
      headline = `Bring back a deleted item of ${q(p.collection)}`;
      break;
    case 'permission': {
      const perms = Array.isArray(p.permissions) ? p.permissions.length : 0;
      headline = `Replace the permissions of ${p.role ? 'a role' : 'the Public role'} (${perms} ${perms === 1 ? 'rule' : 'rules'})`;
      details = ['Changes who may read or write which content. Always needs an administrator.'];
      break;
    }
    case 'publish':
      headline = `${p.unpublish ? 'Unpublish' : 'Publish'} an item of ${q(p.collection)}`;
      break;
    default:
      headline = `Operation ${String(p.kind ?? 'unknown')}`;
  }
  const problems: string[] = [];
  if (plan) {
    if (!plan.permission.allowed) problems.push(plan.permission.reason ?? 'Not permitted for the author.');
    if (plan.error) problems.push(plan.error);
  }
  return {
    headline,
    details,
    class: plan?.class ?? op.class ?? 'instant',
    affectedRows: plan ? plan.affected_rows : null,
    problems,
    warnings: plan?.warnings ?? [],
    reversible: plan ? plan.reversible : null
  };
}

/** Summaries of all operations of a set, matched with their plan entries by position. */
export function summarizeSet(set: ChangeSet): OpSummary[] {
  return set.ops.map((op) => summarizeOp(op, set.plan?.ops.find((o) => o.seq === op.seq)));
}

/** The one-line story of a set, e.g. for a list row: "Add a long text field "subtitle" to "articles"". */
export function headlineOf(set: ChangeSet): string {
  const first = set.ops[0];
  if (!first) return set.title;
  const more = set.ops.length > 1 ? ` (and ${set.ops.length - 1} more ${set.ops.length === 2 ? 'step' : 'steps'})` : '';
  return summarizeOp(first).headline + more;
}

const RISK_TEXT: Record<PlanClass, string> = {
  instant: 'Low risk: takes effect at once; nothing is rewritten and nothing is lost.',
  rewrite: 'Medium risk: rewrites stored data. It may take a while on a large collection and can fail on existing data.',
  destructive: 'High risk: permanently removes data or structure. It can only be taken back as far as the stored copy allows.'
};

/** The risk class explained for people. Unknown classes are described as the highest risk. */
export function riskText(cls: string): string {
  return RISK_TEXT[classMeta(cls).class];
}

const STATUS_LABELS: Record<ChangeSetStatus, string> = {
  proposed: 'Waiting for approval',
  approved: 'Approved',
  applied: 'Applied (live)',
  rejected: 'Rejected',
  failed: 'Failed, nothing changed',
  undone: 'Undone',
  superseded: 'Replaced'
};

/** Words for a status; a refused proposal is shown as such rather than as "rejected by a person". */
export function statusLabel(set: Pick<ChangeSet, 'status' | 'decision'>): string {
  if (set.status === 'rejected' && set.decision?.outcome === 'refused') return 'Refused, nothing changed';
  return STATUS_LABELS[set.status] ?? set.status;
}

export type StatusTone = 'ok' | 'warn' | 'danger' | 'neutral';

export function statusTone(status: ChangeSetStatus): StatusTone {
  switch (status) {
    case 'applied':
      return 'ok';
    case 'proposed':
    case 'approved':
      return 'warn';
    case 'failed':
    case 'rejected':
      return 'danger';
    default:
      return 'neutral';
  }
}

/** Who asked, in words: "assistant (for ed@example.com)", "ed@example.com". Falls back to short ids. */
export function authorLabel(set: Pick<ChangeSet, 'author' | 'author_name' | 'on_behalf_of_name'>): string {
  const short = (id: string) => id.slice(0, 8);
  const name = set.author_name ?? short(set.author.id);
  if (set.author.kind === 'agent') {
    const owner = set.on_behalf_of_name ?? (set.author.on_behalf_of ? short(set.author.on_behalf_of) : null);
    return owner ? `${name} (agent of ${owner})` : `${name} (agent)`;
  }
  return set.author.kind === 'api_token' ? `${name} (API token)` : name;
}

/** The schema steps of a stored plan as `PlanStep`s for the existing `PlanView`. */
export function planSteps(set: Pick<ChangeSet, 'plan'>): PlanStep[] {
  const out: PlanStep[] = [];
  for (const op of set.plan?.ops ?? []) {
    for (const s of op.steps ?? []) {
      out.push({ op: s.kind, description: s.description, sql: (s.sql ?? []).join('\n'), class: s.class });
    }
  }
  return out;
}

/** The reason a button is unavailable, in a sentence, from an ability's code. */
export function whyNot(code: string | undefined, reason: string | undefined): string {
  switch (code) {
    case 'separation_of_duties':
      return 'You proposed this change (or your agent did), so someone else has to review it.';
    case 'approval_level_too_low':
      return reason ?? 'Your role may not approve changes of this risk class.';
    case 'forbidden':
      return 'You are not allowed to do this. Ask an administrator to make you an approver.';
    case 'invalid_state':
      return reason ? `Not possible now: ${reason}.` : 'Not possible in the current state.';
    case 'not_reversible':
      return 'Part of this change cannot be undone.';
    default:
      return reason ?? 'Not available.';
  }
}
