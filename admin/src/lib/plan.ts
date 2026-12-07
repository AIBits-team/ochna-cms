import type { PlanClass, PlanStep } from './api/types';

export interface ClassMeta {
  class: PlanClass;
  label: string;
  /** Maps to a CSS tone: ok | warn | danger. */
  tone: 'ok' | 'warn' | 'danger';
  /** Higher = more disruptive. */
  severity: number;
  description: string;
  requiresConfirm: boolean;
}

const META: Record<PlanClass, ClassMeta> = {
  instant: {
    class: 'instant',
    label: 'Instant',
    tone: 'ok',
    severity: 0,
    description: 'Metadata-only change; no table rewrite and no data loss.',
    requiresConfirm: false
  },
  rewrite: {
    class: 'rewrite',
    label: 'Rewrite',
    tone: 'warn',
    severity: 1,
    description: 'Rewrites table data; may take a long time and lock writes on large tables.',
    requiresConfirm: true
  },
  destructive: {
    class: 'destructive',
    label: 'Destructive',
    tone: 'danger',
    severity: 2,
    description: 'Permanently removes data or structure. Cannot be undone.',
    requiresConfirm: true
  }
};

/**
 * Display metadata for a class. Anything the UI does not recognise (a newer
 * server) is treated as destructive so it can never skip confirmation.
 */
export function classMeta(cls: string): ClassMeta {
  return (META as Record<string, ClassMeta | undefined>)[cls] ?? {
    ...META.destructive,
    label: cls || 'Unknown',
    description: 'Unrecognised step class; treated as destructive.'
  };
}

/** Steps that need an explicit confirmation (rewrite or destructive). */
export function risky(plan: readonly PlanStep[]): PlanStep[] {
  return plan.filter((s) => classMeta(s.class).requiresConfirm);
}

export function requiresConfirmation(plan: readonly PlanStep[]): boolean {
  return risky(plan).length > 0;
}

/** The most disruptive class in the plan; `instant` for an empty plan. */
export function worstClass(plan: readonly PlanStep[]): PlanClass {
  let worst: ClassMeta = META.instant;
  for (const s of plan) {
    const m = classMeta(s.class);
    if (m.severity > worst.severity) worst = m;
  }
  return worst.class;
}

export function countByClass(plan: readonly PlanStep[]): Record<PlanClass, number> {
  const counts: Record<PlanClass, number> = { instant: 0, rewrite: 0, destructive: 0 };
  for (const s of plan) counts[classMeta(s.class).class] += 1;
  return counts;
}

/** e.g. "3 steps: 2 instant, 1 destructive" */
export function summarizePlan(plan: readonly PlanStep[]): string {
  if (plan.length === 0) return 'No changes';
  const counts = countByClass(plan);
  const parts = (['instant', 'rewrite', 'destructive'] as const)
    .filter((c) => counts[c] > 0)
    .map((c) => `${counts[c]} ${c}`);
  return `${plan.length} ${plan.length === 1 ? 'step' : 'steps'}: ${parts.join(', ')}`;
}

/** Label for the apply button, given the plan. */
export function applyLabel(plan: readonly PlanStep[]): string {
  const n = risky(plan).length;
  if (n === 0) return 'Apply migration';
  return `Confirm and apply (${n} risky ${n === 1 ? 'step' : 'steps'})`;
}

export interface SchemaChange {
  from: number;
  to: number;
}

/** Returns the change if the live version differs from the previously seen one. */
export function detectVersionChange(
  previous: number | null | undefined,
  next: number
): SchemaChange | null {
  if (previous === null || previous === undefined || previous === next) return null;
  return { from: previous, to: next };
}
