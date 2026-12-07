import { describe, expect, it } from 'vitest';
import type { PlanStep } from './api/types';
import {
  applyLabel,
  classMeta,
  countByClass,
  detectVersionChange,
  requiresConfirmation,
  risky,
  summarizePlan,
  worstClass
} from './plan';

const s = (cls: string, op = 'op'): PlanStep => ({ op, sql: 'SELECT 1', class: cls as PlanStep['class'] });

describe('classMeta', () => {
  it('maps each class to a tone and confirm requirement', () => {
    expect(classMeta('instant')).toMatchObject({ label: 'Instant', tone: 'ok', requiresConfirm: false });
    expect(classMeta('rewrite')).toMatchObject({ label: 'Rewrite', tone: 'warn', requiresConfirm: true });
    expect(classMeta('destructive')).toMatchObject({ label: 'Destructive', tone: 'danger', requiresConfirm: true });
  });

  it('treats unknown classes as destructive so they cannot skip confirmation', () => {
    const m = classMeta('quantum');
    expect(m.tone).toBe('danger');
    expect(m.requiresConfirm).toBe(true);
    expect(m.label).toBe('quantum');
  });
});

describe('plan helpers', () => {
  it('instant-only plans need no confirmation', () => {
    const plan = [s('instant'), s('instant')];
    expect(requiresConfirmation(plan)).toBe(false);
    expect(worstClass(plan)).toBe('instant');
    expect(applyLabel(plan)).toBe('Apply migration');
  });

  it('empty plan is instant and needs no confirmation', () => {
    expect(requiresConfirmation([])).toBe(false);
    expect(worstClass([])).toBe('instant');
    expect(summarizePlan([])).toBe('No changes');
  });

  it('rewrite or destructive steps require confirmation', () => {
    expect(requiresConfirmation([s('instant'), s('rewrite')])).toBe(true);
    expect(requiresConfirmation([s('destructive')])).toBe(true);
    expect(risky([s('instant'), s('rewrite'), s('destructive')])).toHaveLength(2);
  });

  it('worstClass picks the most disruptive', () => {
    expect(worstClass([s('instant'), s('rewrite')])).toBe('rewrite');
    expect(worstClass([s('rewrite'), s('destructive'), s('instant')])).toBe('destructive');
  });

  it('counts and summarises', () => {
    const plan = [s('instant'), s('instant'), s('destructive')];
    expect(countByClass(plan)).toEqual({ instant: 2, rewrite: 0, destructive: 1 });
    expect(summarizePlan(plan)).toBe('3 steps: 2 instant, 1 destructive');
    expect(summarizePlan([s('rewrite')])).toBe('1 step: 1 rewrite');
  });

  it('labels the apply button by number of risky steps', () => {
    expect(applyLabel([s('rewrite')])).toBe('Confirm and apply (1 risky step)');
    expect(applyLabel([s('rewrite'), s('destructive')])).toBe('Confirm and apply (2 risky steps)');
  });
});

describe('detectVersionChange', () => {
  it('ignores the first observation and unchanged versions', () => {
    expect(detectVersionChange(null, 3)).toBeNull();
    expect(detectVersionChange(undefined, 3)).toBeNull();
    expect(detectVersionChange(3, 3)).toBeNull();
  });
  it('reports a change in either direction', () => {
    expect(detectVersionChange(3, 4)).toEqual({ from: 3, to: 4 });
    expect(detectVersionChange(4, 2)).toEqual({ from: 4, to: 2 });
  });
});
