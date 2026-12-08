<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { ApiError, RateLimitedError, describeError, mockCredentials, NetworkError } from '#lib/api/index.ts';
  import { auth } from '#lib/stores/auth.svelte.ts';

  let email = $state('');
  let password = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  /** Seconds left of a 429 lockout (0 = not locked). */
  let wait = $state(0);
  let timer: ReturnType<typeof setInterval> | null = null;
  let emailInput = $state<HTMLInputElement>();
  let demo = $state<Awaited<ReturnType<typeof mockCredentials>>>(null);

  onMount(async () => {
    demo = await mockCredentials();
    emailInput?.focus();
  });

  const locked = $derived(wait > 0);

  function startCountdown(seconds: number) {
    wait = seconds;
    if (timer) clearInterval(timer);
    timer = setInterval(() => {
      wait -= 1;
      if (wait <= 0) {
        wait = 0;
        if (timer) clearInterval(timer);
        timer = null;
        error = null;
      }
    }, 1000);
  }

  onDestroy(() => {
    if (timer) clearInterval(timer);
  });

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy || locked) return;
    error = null;
    busy = true;
    try {
      await auth.login(email.trim(), password);
      // The route guard in the layout takes it from here.
    } catch (e) {
      password = '';
      if (e instanceof RateLimitedError) {
        startCountdown(e.retryAfter);
        error = 'Too many failed attempts.';
      } else if (e instanceof ApiError && e.status === 401) {
        error = 'Wrong email or password.';
      } else if (e instanceof NetworkError) {
        error = `Cannot reach the server. ${describeError(e)}`;
      } else {
        error = describeError(e);
      }
    } finally {
      busy = false;
    }
  }

  function fill(who: 'admin' | 'editor' | 'reviewer') {
    if (!demo) return;
    email = demo[who].email;
    password = demo[who].password;
  }
</script>

<svelte:head>
  <title>Sign in · Ochna admin</title>
</svelte:head>

<div class="card login">
  <h1>Sign in to Ochna</h1>

  {#if auth.notice}
    <p class="banner warn" role="status" data-testid="login-notice">{auth.notice}</p>
  {/if}
  {#if auth.bootError}
    <div class="banner err" role="alert">
      <p>Could not reach the backend to resume your session: {auth.bootError}</p>
      <button type="button" onclick={() => auth.bootstrap(true)}>Try again</button>
    </div>
  {/if}

  <form onsubmit={submit}>
    <div class="field">
      <label for="login-email">Email</label>
      <input
        id="login-email"
        type="email"
        name="email"
        autocomplete="username"
        required
        bind:value={email}
        bind:this={emailInput}
      />
    </div>
    <div class="field">
      <label for="login-password">Password</label>
      <input
        id="login-password"
        type="password"
        name="password"
        autocomplete="current-password"
        required
        bind:value={password}
        aria-describedby={error ? 'login-error' : undefined}
      />
    </div>

    <div aria-live="polite" id="login-error">
      {#if error}
        <p class="banner err" role="alert" data-testid="login-error">
          {error}
          {#if locked}
            <span data-testid="login-wait">Try again in {wait} s.</span>
          {/if}
        </p>
      {/if}
    </div>

    <button type="submit" class="primary" disabled={busy || locked} data-testid="login-submit">
      {busy ? 'Signing in…' : locked ? `Wait ${wait} s` : 'Sign in'}
    </button>
  </form>

  {#if demo}
    <div class="demo" data-testid="mock-credentials">
      <p class="muted">Mock mode demo accounts:</p>
      <ul>
        <li>
          <button type="button" class="link" onclick={() => fill('admin')}>Administrator</button>
          <code>{demo.admin.email}</code> / <code>{demo.admin.password}</code>
        </li>
        <li>
          <button type="button" class="link" onclick={() => fill('editor')}>Editor</button>
          <code>{demo.editor.email}</code> / <code>{demo.editor.password}</code>
        </li>
        <li>
          <button type="button" class="link" onclick={() => fill('reviewer')}>Reviewer</button>
          <code>{demo.reviewer.email}</code> / <code>{demo.reviewer.password}</code>
        </li>
      </ul>
    </div>
  {/if}
</div>

<style>
  .login {
    padding: var(--space-5);
  }
  form {
    display: grid;
    gap: var(--space-4);
  }
  .field {
    display: grid;
    gap: var(--space-1);
  }
  .field input {
    width: 100%;
  }
  .banner {
    margin: 0 0 var(--space-3);
  }
  #login-error:empty {
    display: none;
  }
  .demo {
    margin-top: var(--space-5);
    padding-top: var(--space-4);
    border-top: 1px solid var(--border);
    font-size: var(--text-sm);
  }
  .demo p {
    margin: 0 0 var(--space-2);
  }
  .demo ul {
    margin: 0;
    padding-left: var(--space-4);
    display: grid;
    gap: var(--space-2);
  }
</style>
