import { describe, expect, it } from 'vitest';
import type { ChangeSet, OpPlan, StoredChangeOp } from '../api/types';
import {
  authorLabel,
  headlineOf,
  planSteps,
  riskText,
  shortValue,
  statusLabel,
  summarizeOp,
  summarizeSet,
  typeWords,
  whyNot
} from './summary';

const op = (payload: Record<string, unknown>, cls: StoredChangeOp['class'] = 'instant'): StoredChangeOp => ({
  seq: 0,
  kind: String(payload.kind),
  class: cls,
  payload: payload as StoredChangeOp['payload'],
  inverse: null
});

const plan = (over: Partial<OpPlan> = {}): OpPlan => ({
  seq: 0,
  kind: 'schema',
  summary: '',
  class: 'instant',
  affected_rows: 0,
  permission: { allowed: true },
  reversible: true,
  ...over
});

describe('summarizeOp (schema)', () => {
  it('explains an optional new field without developer words', () => {
    const s = summarizeOp(
      op({ kind: 'schema', action: 'add_field', collection: 'articles', field: { name: 'subtitle', type: 'text' } }),
      plan({ affected_rows: 57 })
    );
    expect(s.headline).toBe('Add a long text field "subtitle" to "articles"');
    expect(s.details.join(' ')).toContain('optional');
    expect(s.details.join(' ')).toContain('existing items keep working');
    expect(s.class).toBe('instant');
    expect(s.affectedRows).toBe(57);
    expect(s.reversible).toBe(true);
    expect(JSON.stringify(s)).not.toContain('ALTER');
  });

  it('says what happens to existing rows for a required field', () => {
    const withDefault = summarizeOp(
      op({ kind: 'schema', action: 'add_field', collection: 'a', field: { name: 'n', type: 'integer', nullable: false, default: 0 } })
    );
    expect(withDefault.details[0]).toContain('required');
    expect(withDefault.details[0]).toContain('0');
    const without = summarizeOp(
      op({ kind: 'schema', action: 'add_field', collection: 'a', field: { name: 'n', type: 'integer', nullable: false } })
    );
    expect(without.details[0]).toContain('collection is empty');
  });

  it('describes creating a collection with its fields', () => {
    const s = summarizeOp(
      op({
        kind: 'schema',
        action: 'create_collection',
        name: 'products',
        fields: [
          { name: 'name', type: 'string', nullable: false },
          { name: 'price', type: 'decimal' }
        ]
      })
    );
    expect(s.headline).toBe('Create a new collection "products"');
    expect(s.details).toEqual([
      'With 2 fields:',
      '"name" (short text, required)',
      '"price" (decimal number, optional)'
    ]);
  });

  it('warns about drops and renames', () => {
    const drop = summarizeOp(op({ kind: 'schema', action: 'drop_field', collection: 'a', field: 'secret' }, 'destructive'));
    expect(drop.headline).toBe('Remove the field "secret" from "a"');
    expect(drop.details[0]).toContain('deleted');
    expect(drop.class).toBe('destructive');
    const drop2 = summarizeOp(op({ kind: 'schema', action: 'drop_collection', collection: 'a' }, 'destructive'));
    expect(drop2.details[0]).toContain('every item');
    const update = summarizeOp(
      op({ kind: 'schema', action: 'update_field', collection: 'a', field: 'views', patch: { name: 'hits', type: 'bigint', nullable: true } }, 'rewrite')
    );
    expect(update.headline).toBe('Change the field "views" of "a"');
    expect(update.details[0]).toBe('Rename it to "hits", change its type to large whole number, make it optional.');
  });

  it('describes annotation changes as notes only', () => {
    const s = summarizeOp(op({ kind: 'schema', action: 'update_collection', collection: 'a', patch: { agent_hint: 'x' } }));
    expect(s.details[0]).toContain('hint for AI agents');
    expect(s.details[0]).toContain('No data is touched');
  });
});

describe('summarizeOp (items, permissions)', () => {
  it('shows the values of item writes, cut when long', () => {
    const s = summarizeOp(op({ kind: 'item_create', collection: 'a', data: { title: 'Hello', body: 'x'.repeat(200) } }));
    expect(s.headline).toBe('Create an item in "a"');
    expect(s.details[0]).toContain('title = "Hello"');
    expect(s.details[0].length).toBeLessThan(160);
    expect(summarizeOp(op({ kind: 'item_update', collection: 'a', key: 'k', data: { views: 3 } })).details[0]).toBe('Sets views = 3.');
    expect(summarizeOp(op({ kind: 'item_delete', collection: 'a', key: 'k' }, 'destructive')).headline).toBe('Delete an item of "a"');
  });

  it('describes permission changes and publishing', () => {
    expect(summarizeOp(op({ kind: 'permission', role: null, permissions: [{}, {}] })).headline).toBe(
      'Replace the permissions of the Public role (2 rules)'
    );
    expect(summarizeOp(op({ kind: 'publish', collection: 'a', key: 'k', unpublish: true })).headline).toBe('Unpublish an item of "a"');
  });

  it('reports problems from the dry run', () => {
    const s = summarizeOp(
      op({ kind: 'item_delete', collection: 'a', key: 'k' }),
      plan({ permission: { allowed: false, reason: 'no delete permission' }, error: 'not found', warnings: ['careful'] })
    );
    expect(s.problems).toEqual(['no delete permission', 'not found']);
    expect(s.warnings).toEqual(['careful']);
  });

  it('copes with unknown operations', () => {
    expect(summarizeOp(op({ kind: 'teleport' })).headline).toBe('Operation teleport');
    expect(summarizeOp(op({ kind: 'schema', action: 'warp' })).headline).toContain('warp');
  });
});

describe('set level helpers', () => {
  const set = {
    id: 's1',
    title: 'Add subtitle',
    status: 'proposed',
    risk: 'instant',
    decision: { outcome: 'needs_approval' },
    author: { kind: 'agent', id: '12345678-aaaa', on_behalf_of: 'ffffffff-bbbb' },
    author_name: 'assistant',
    on_behalf_of_name: 'ed@example.com',
    ops: [
      op({ kind: 'schema', action: 'add_field', collection: 'articles', field: { name: 'subtitle', type: 'text' } }),
      { ...op({ kind: 'item_create', collection: 'articles', data: { title: 't' } }), seq: 1 }
    ],
    plan: {
      ops: [
        plan({ seq: 0, steps: [{ kind: 'add_column', class: 'instant', description: 'add column', sql: ['ALTER TABLE x', 'second'] }] }),
        plan({ seq: 1, kind: 'item_create', affected_rows: 1 })
      ]
    }
  } as unknown as ChangeSet;

  it('headline mentions further steps', () => {
    expect(headlineOf(set)).toBe('Add a long text field "subtitle" to "articles" (and 1 more step)');
    expect(headlineOf({ ...set, ops: [] })).toBe('Add subtitle');
  });

  it('summarizes every operation with its plan', () => {
    const all = summarizeSet(set);
    expect(all).toHaveLength(2);
    expect(all[1].affectedRows).toBe(1);
  });

  it('turns the stored plan into steps for the plan view', () => {
    expect(planSteps(set)).toEqual([{ op: 'add_column', description: 'add column', sql: 'ALTER TABLE x\nsecond', class: 'instant' }]);
    expect(planSteps({ plan: null })).toEqual([]);
  });

  it('labels who asked and what state it is in', () => {
    expect(authorLabel(set)).toBe('assistant (agent of ed@example.com)');
    expect(authorLabel({ author: { kind: 'user', id: 'abcdef012345' }, author_name: null, on_behalf_of_name: null })).toBe('abcdef01');
    expect(statusLabel({ status: 'proposed', decision: null })).toBe('Waiting for approval');
    expect(statusLabel({ status: 'rejected', decision: { outcome: 'refused' } })).toBe('Refused, nothing changed');
    expect(statusLabel({ status: 'rejected', decision: null })).toBe('Rejected');
  });

  it('explains risk and refusals; unknown classes count as the highest risk', () => {
    expect(riskText('instant')).toContain('Low risk');
    expect(riskText('wild')).toContain('High risk');
    expect(whyNot('separation_of_duties', undefined)).toContain('someone else');
    expect(whyNot('approval_level_too_low', 'up to instant')).toBe('up to instant');
    expect(whyNot('forbidden', undefined)).toContain('approver');
    expect(whyNot('invalid_state', 'the change set is applied')).toContain('applied');
    expect(whyNot('weird', undefined)).toBe('Not available.');
  });

  it('formats small things', () => {
    expect(typeWords('uuid')).toBe('identifier');
    expect(typeWords('mystery')).toBe('mystery');
    expect(shortValue(null)).toBe('empty');
    expect(shortValue('x'.repeat(100)).length).toBe(60);
  });
});
