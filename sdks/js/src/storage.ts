/** The credentials of a logged-in user. */
export interface Tokens {
  accessToken: string;
  refreshToken?: string | undefined;
  /** Epoch milliseconds at which the access token expires, if known. Informational. */
  expiresAt?: number | undefined;
}

/**
 * Where the client keeps tokens. Implement it to persist them (cookies, `localStorage`,
 * a secure store). Methods may be synchronous or return a promise.
 */
export interface TokenStorage {
  get(): Tokens | null | undefined | Promise<Tokens | null | undefined>;
  /** Called with `null` to clear (logout, rejected refresh token). */
  set(tokens: Tokens | null): void | Promise<void>;
}

/** The default storage: tokens live in memory for the lifetime of the client. */
export class MemoryTokenStorage implements TokenStorage {
  #tokens: Tokens | null = null;
  get(): Tokens | null {
    return this.#tokens;
  }
  set(tokens: Tokens | null): void {
    this.#tokens = tokens;
  }
}

/** The subset of the Web Storage API used by `webTokenStorage`. */
export interface WebStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

/**
 * Persist tokens in a Web Storage object (`localStorage`, `sessionStorage`).
 * Note that anything in web storage is readable by scripts on the page.
 */
export function webTokenStorage(storage: WebStorageLike, key = 'ochna.tokens'): TokenStorage {
  return {
    get() {
      const raw = storage.getItem(key);
      if (raw === null) return null;
      try {
        const parsed = JSON.parse(raw) as Partial<Tokens> | null;
        if (parsed && typeof parsed.accessToken === 'string') return parsed as Tokens;
      } catch {
        // fall through: treat corrupt content as "no tokens"
      }
      return null;
    },
    set(tokens) {
      if (tokens === null) storage.removeItem(key);
      else storage.setItem(key, JSON.stringify(tokens));
    }
  };
}
