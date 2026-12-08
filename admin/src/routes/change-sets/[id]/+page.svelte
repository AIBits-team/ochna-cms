<script lang="ts">
  import { page } from '$app/state';
  import { onMount } from 'svelte';
  import { ApiError, api, describeError, type ChangeSet, type ChangeSetActivity } from '#lib/api/index.ts';
  import ClassBadge from '#lib/components/ClassBadge.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import PlanView from '#lib/components/PlanView.svelte';
  import StatusTag from '#lib/components/StatusTag.svelte';
  import { authorLabel, planSteps, riskText, summarizeSet, whyNot } from '#lib/changesets/summary.ts';
  import { formatTimestamp } from '#lib/datetime.ts';
  import { live } from '#lib/stores/live.svelte.ts';

  const id = $derived(page.params.id ?? '');
  const POLL_MS = 3000;
  // A plain copy of the id: the derived value is inert once the route is left, and these functions outlive it.
  let current = '';

  let set = $state<ChangeSet | null>(null);
  let trail = $state<ChangeSetActivity[]>([]);
  let loading = $state(true);
  let error = $state<{ status: number | null; message: string } | null>(null);
  let trailError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let notice = $state<{ text: string; href?: string; link?: string } | null>(null);
  let busy = $state<'approve' | 'reject' | 'undo' | null>(null);
  let rejecting = $state(false);
  let rejectNote = $state('');
  let undoing = $state(false);

  const summaries = $derived(set ? summarizeSet(set) : []);
  const abilities = $derived(set?.abilities);
  const steps = $derived(set ? planSteps(set) : []);
  const waiting = $derived(set?.status === 'proposed');

  async function loadTrail(target: string) {
    try {
      const t = await api.getChangeSetActivity(target);
      if (target === current) {
        trail = t;
        trailError = null;
      }
    } catch (e) {
      trailError = describeError(e);
    }
  }

  async function load(quiet = false) {
    const target = current;
    if (!quiet) loading = true;
    try {
      const s = await api.getChangeSet(target);
      if (target !== current) return;
      const changed = !set || set.status !== s.status || set.id !== s.id;
      set = s;
      error = null;
      if (changed || !quiet) await loadTrail(target);
    } catch (e) {
      if (target !== current) return;
      // Keep showing what we have when only a background refresh fails.
      if (!quiet || !set) error = { status: e instanceof ApiError ? e.status : null, message: describeError(e) };
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    current = id;
    set = null;
    trail = [];
    notice = null;
    actionError = null;
    void load();
  });

  // Live status: follow a set that is waiting (someone else may decide it).
  onMount(() => {
    const t = setInterval(() => {
      if (document.visibilityState !== 'hidden' && set?.status === 'proposed') void load(true);
    }, POLL_MS);
    return () => clearInterval(t);
  });

  async function run<T>(what: 'approve' | 'reject' | 'undo', fn: () => Promise<T>): Promise<T | null> {
    busy = what;
    actionError = null;
    try {
      return await fn();
    } catch (e) {
      actionError = describeError(e);
      // The state may have moved under us (someone else decided): show the truth.
      await load(true);
      return null;
    } finally {
      busy = null;
    }
  }

  async function approve() {
    const target = current;
    const done = await run('approve', () => api.approveChangeSet(target));
    if (!done) return;
    set = done;
    notice = { text: done.status === 'applied' ? 'Approved and applied: the change is live.' : `Approved. The change set is now ${done.status}.` };
    await loadTrail(target);
    void live.refresh();
  }

  async function reject() {
    const target = current;
    const done = await run('reject', () => api.rejectChangeSet(target, rejectNote));
    rejecting = false;
    if (!done) return;
    set = done;
    rejectNote = '';
    notice = { text: 'Rejected: nothing was changed.' };
    await loadTrail(target);
  }

  async function undo() {
    const target = current;
    const done = await run('undo', () => api.undoChangeSet(target));
    undoing = false;
    if (!done) return;
    notice = done.applied
      ? { text: 'Undone: the change was taken back.' }
      : { text: 'The undo was proposed. It waits for someone who may approve it.', href: `/change-sets/${done.change_set.id}`, link: 'Review the undo' };
    await load(true);
    await loadTrail(target);
    void live.refresh();
  }

  const ACTION_WORDS: Record<string, string> = {
    'change_set.propose': 'proposed this change',
    'change_set.approve': 'approved it',
    'change_set.apply': 'applied it',
    'change_set.reject': 'rejected it',
    'change_set.undo': 'undid it',
    'change_set.fail': 'tried to apply it, which failed',
    'schema.apply': 'changed the data model',
    'agent.budget_exceeded': 'ran out of its daily budget'
  };
  const actionWords = (a: string) => ACTION_WORDS[a] ?? a.replace(/[._]/g, ' ');
  const actorWords = (a: ChangeSetActivity['actor']) => {
    const kind = a.kind === 'agent' ? 'Agent' : a.kind === 'token' ? 'API token' : 'Person';
    return `${kind} ${a.id ? a.id.slice(0, 8) : ''}`.trim();
  };
</script>

<svelte:head>
  <title>{set ? set.title : 'Change set'} · Ochna admin</title>
</svelte:head>

<p class="back"><a href="/change-sets">&larr; All change sets</a></p>

{#if error}
  <div class="banner err" role="alert" data-testid="detail-error">
    <p>
      {#if error.status === 404}This change set does not exist, or you are not allowed to see it.{:else}Cannot load this change set: {error.message}{/if}
    </p>
    <button type="button" onclick={() => load()}>Try again</button>
  </div>
{:else if loading || !set}
  <p class="muted" role="status">Loading change set…</p>
{:else}
  <div class="page-title">
    <h1 data-testid="cs-title">{set.title}</h1>
    <div class="badges">
      <StatusTag {set} />
      <span data-testid="risk-badge"><ClassBadge cls={set.risk} /></span>
    </div>
  </div>
  <p class="meta muted">
    Asked by <strong data-testid="cs-author">{authorLabel(set)}</strong> &middot; {formatTimestamp(set.created_at)}
    {#if set.decided_by_name}&middot; decided by <strong>{set.decided_by_name}</strong>{/if}
    {#if set.undo_of}&middot; <a href="/change-sets/{set.undo_of}">this undoes another change set</a>{/if}
  </p>

  {#if notice}
    <p class="banner ok" role="status" data-testid="notice">
      {notice.text}
      {#if notice.href}<a href={notice.href}>{notice.link}</a>{/if}
    </p>
  {/if}
  {#if actionError}<p class="banner err" role="alert" data-testid="action-error">{actionError}</p>{/if}
  {#if set.status === 'failed' || (set.error && set.status !== 'proposed')}
    <p class="banner {set.status === 'failed' ? 'err' : 'warn'}" role="alert" data-testid="set-error">{set.error ?? 'Applying failed; nothing was changed.'}</p>
  {/if}

  <section class="card" aria-labelledby="what-h" data-testid="what-changes">
    <h2 id="what-h">What will change</h2>
    <ol class="ops">
      {#each summaries as s, i (i)}
        <li data-testid="op-summary" data-class={s.class}>
          <div class="op-head">
            <strong data-testid="op-headline">{s.headline}</strong>
            <ClassBadge cls={s.class} />
          </div>
          {#each s.details as d (d)}<p class="detail">{d}</p>{/each}
          {#if s.affectedRows !== null && s.affectedRows > 0}
            <p class="detail muted">Touches {s.affectedRows} {s.affectedRows === 1 ? 'row' : 'rows'}.</p>
          {/if}
          {#each s.warnings as w (w)}<p class="detail warn-text">Warning: {w}</p>{/each}
          {#each s.problems as p (p)}<p class="detail err-text" role="alert">Problem: {p}</p>{/each}
          {#if s.reversible === false}<p class="detail warn-text">This step cannot be undone.</p>{/if}
        </li>
      {/each}
    </ol>
    <p class="risk-line" data-testid="risk-text"><ClassBadge cls={set.risk} /> {riskText(set.risk)}</p>
    {#if set.reason}
      <p class="reason"><span class="muted">Reason given:</span> {set.reason}</p>
    {/if}
    {#if waiting && set.decision?.reasons?.length}
      <div class="why" data-testid="why-approval">
        <p><strong>Why it waits for a person:</strong></p>
        <ul>{#each set.decision.reasons as r (r)}<li>{r}</li>{/each}</ul>
      </div>
    {/if}
  </section>

  {#if steps.length}
    <details class="card preview" data-testid="preview">
      <summary>Preview of the technical steps ({steps.length})</summary>
      <PlanView plan={steps} />
    </details>
  {/if}

  <section class="card" aria-labelledby="decide-h" data-testid="decision-panel">
    <h2 id="decide-h">Decision</h2>
    {#if !abilities}
      <p class="muted">This server does not report what you may do with a change set.</p>
    {:else}
      <div class="buttons">
        {#if waiting}
          <button type="button" class="primary" disabled={!abilities.approve.allowed || busy !== null} onclick={approve} aria-describedby="approve-why" data-testid="approve">
            {busy === 'approve' ? 'Applying…' : 'Approve and apply'}
          </button>
          <button type="button" class="danger" disabled={!abilities.reject.allowed || busy !== null} onclick={() => (rejecting = true)} aria-describedby="reject-why" data-testid="reject">Reject</button>
        {/if}
        {#if set.status === 'applied'}
          <button type="button" disabled={!abilities.undo.allowed || busy !== null} onclick={() => (undoing = true)} aria-describedby="undo-why" data-testid="undo">
            {busy === 'undo' ? 'Undoing…' : abilities.undo_applies_now ? 'Undo this change' : 'Propose to undo'}
          </button>
        {/if}
      </div>
      {#if waiting && !abilities.approve.allowed}
        <p class="muted" id="approve-why" data-testid="approve-why">Approving: {whyNot(abilities.approve.code, abilities.approve.reason)}</p>
      {/if}
      {#if waiting && !abilities.reject.allowed}
        <p class="muted" id="reject-why">Rejecting: {whyNot(abilities.reject.code, abilities.reject.reason)}</p>
      {/if}
      {#if set.status === 'applied'}
        {#if !abilities.undo.allowed}
          <p class="muted" id="undo-why" data-testid="undo-why">Undoing: {whyNot(abilities.undo.code, abilities.undo.reason)}</p>
        {:else if !abilities.undo_applies_now}
          <p class="muted" id="undo-why">Taking this back is itself a change that needs someone allowed to approve it, so it will wait for them.</p>
        {/if}
      {/if}
      {#if !waiting && set.status !== 'applied'}
        <p class="muted" data-testid="no-actions">Nothing more can be done with a change set that is {set.status}.</p>
      {/if}
    {/if}
  </section>

  <section class="card" aria-labelledby="trail-h" data-testid="activity">
    <h2 id="trail-h">Activity</h2>
    {#if trailError}
      <p class="banner err" role="alert">Cannot load the activity trail: {trailError}</p>
    {:else if trail.length === 0}
      <p class="muted">No activity recorded yet.</p>
    {:else}
      <ol class="trail">
        {#each trail as a (a.id)}
          <li data-testid="activity-row">
            <time datetime={a.at}>{formatTimestamp(a.at)}</time>
            <span>{actorWords(a.actor)} {actionWords(a.action)}</span>
          </li>
        {/each}
      </ol>
    {/if}
  </section>

  <ConfirmDialog
    open={rejecting}
    title="Reject this change set?"
    confirmLabel="Reject"
    danger
    busy={busy === 'reject'}
    onconfirm={reject}
    oncancel={() => (rejecting = false)}
  >
    <p>Nothing will be changed. The author can propose again.</p>
    <label for="reject-note">Note for the author (optional)</label>
    <textarea id="reject-note" rows="3" bind:value={rejectNote} data-testid="reject-note"></textarea>
  </ConfirmDialog>

  <ConfirmDialog
    open={undoing}
    title={abilities?.undo_applies_now ? 'Undo this change?' : 'Propose to undo this change?'}
    confirmLabel={abilities?.undo_applies_now ? 'Undo now' : 'Propose the undo'}
    danger
    busy={busy === 'undo'}
    onconfirm={undo}
    oncancel={() => (undoing = false)}
  >
    <p>
      {#if abilities?.undo_applies_now}
        The change is taken back at once. Anything stored in a field that is removed again is deleted.
      {:else}
        An undo set is proposed; it takes effect only after someone allowed to approve it says yes.
      {/if}
    </p>
  </ConfirmDialog>
{/if}

<style>
  .back {
    margin: 0 0 var(--space-2);
  }
  .badges {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    flex-wrap: wrap;
  }
  .meta {
    margin-top: 0;
  }
  .card {
    margin-bottom: var(--space-4);
    max-width: 56rem;
  }
  h2 {
    margin-top: 0;
    font-size: var(--text-lg);
  }
  .ops {
    list-style: decimal;
    padding-left: var(--space-5);
    display: grid;
    gap: var(--space-3);
  }
  .op-head {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    flex-wrap: wrap;
  }
  .detail {
    margin: var(--space-1) 0 0;
  }
  .warn-text {
    color: var(--warn-fg);
  }
  .err-text {
    color: var(--danger-fg);
  }
  .risk-line {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    flex-wrap: wrap;
  }
  .why ul {
    margin: 0;
    padding-left: var(--space-5);
  }
  .buttons {
    display: flex;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .trail {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .trail li {
    display: flex;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .trail time {
    color: var(--text-muted);
    min-width: 11rem;
  }
  .preview summary {
    cursor: pointer;
    font-weight: 600;
  }
  textarea {
    width: 100%;
  }
</style>
