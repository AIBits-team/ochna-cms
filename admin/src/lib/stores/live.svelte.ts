import { api, describeError, type Schema } from '#lib/api/index.ts';
import { detectVersionChange, type SchemaChange } from '#lib/plan.ts';

export const POLL_MS = 3000;

export type Connection = 'checking' | 'online' | 'offline';

/** Polls /schema and /health; exposes reactive state for the layout and pages. */
class LiveState {
  schema = $state<Schema | null>(null);
  schemaError = $state<string | null>(null);
  connection = $state<Connection>('checking');
  healthError = $state<string | null>(null);
  /** Set when the version changes between two polls; cleared by dismiss(). */
  change = $state<SchemaChange | null>(null);

  /** The schema needs a signed-in user; the layout turns this on after login. */
  #schemaEnabled = false;
  #timer: ReturnType<typeof setInterval> | null = null;
  #users = 0;
  #healthBusy = false;
  #schemaBusy = false;

  /** Reference-counted so layout re-mounts don't double the polling. */
  start(): () => void {
    this.#users += 1;
    if (this.#users === 1) {
      void this.refresh();
      this.#timer = setInterval(() => {
        if (typeof document === 'undefined' || !document.hidden) void this.refresh();
      }, POLL_MS);
    }
    return () => {
      this.#users -= 1;
      if (this.#users === 0 && this.#timer) {
        clearInterval(this.#timer);
        this.#timer = null;
      }
    };
  }

  async refresh(): Promise<void> {
    await Promise.all([this.#pollHealth(), this.#pollSchema()]);
  }

  async #pollHealth(): Promise<void> {
    if (this.#healthBusy) return;
    this.#healthBusy = true;
    try {
      await api.health();
      this.connection = 'online';
      this.healthError = null;
    } catch (e) {
      this.connection = 'offline';
      this.healthError = describeError(e);
    } finally {
      this.#healthBusy = false;
    }
  }

  /** Start or stop polling `GET /schema` (stopping also forgets the cached schema). */
  setSchemaPolling(on: boolean): void {
    if (this.#schemaEnabled === on) return;
    this.#schemaEnabled = on;
    if (on) void this.refresh();
    else this.reset();
  }

  async #pollSchema(): Promise<void> {
    if (!this.#schemaEnabled || this.#schemaBusy) return;
    this.#schemaBusy = true;
    try {
      const next = await api.getSchema();
      if (!this.#schemaEnabled) return; // signed out while the request was in flight
      const change = detectVersionChange(this.schema?.version, next.version);
      if (change) this.change = change;
      this.schema = next;
      this.schemaError = null;
    } catch (e) {
      if (this.#schemaEnabled) this.schemaError = describeError(e);
    } finally {
      this.#schemaBusy = false;
    }
  }

  dismiss(): void {
    this.change = null;
  }

  /** Forget everything that belongs to the signed-in user (on sign-out). */
  reset(): void {
    this.schema = null;
    this.schemaError = null;
    this.change = null;
  }
}

export const live = new LiveState();
