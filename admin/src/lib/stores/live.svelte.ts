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

  #timer: ReturnType<typeof setInterval> | null = null;
  #users = 0;
  #inflight = false;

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
    if (this.#inflight) return;
    this.#inflight = true;
    try {
      await Promise.all([this.#pollHealth(), this.#pollSchema()]);
    } finally {
      this.#inflight = false;
    }
  }

  async #pollHealth(): Promise<void> {
    try {
      await api.health();
      this.connection = 'online';
      this.healthError = null;
    } catch (e) {
      this.connection = 'offline';
      this.healthError = describeError(e);
    }
  }

  async #pollSchema(): Promise<void> {
    try {
      const next = await api.getSchema();
      const change = detectVersionChange(this.schema?.version, next.version);
      if (change) this.change = change;
      this.schema = next;
      this.schemaError = null;
    } catch (e) {
      this.schemaError = describeError(e);
    }
  }

  dismiss(): void {
    this.change = null;
  }
}

export const live = new LiveState();
