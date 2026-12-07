import type { TokenPair } from './types';

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export const REFRESH_KEY = 'ochna.refresh_token';

/**
 * Token holder.
 *
 * Tradeoff: the access token lives in memory only (gone on reload, invisible
 * to other tabs, not persisted), while the refresh token is kept in
 * localStorage so a reload does not force a new login. localStorage is readable
 * by any script on the origin, so an XSS bug would expose the refresh token.
 * The alternative (an httpOnly cookie) needs same-site cookie support in the
 * server; until then this is the pragmatic choice. Refresh tokens should be
 * rotated by the server on every use and revocable via /auth/logout.
 */
export class TokenStore {
  #access: string | null = null;
  #expiresAt = 0;
  /** Used when there is no storage, and as the fallback when storage is unreadable. */
  #refresh: string | null = null;
  readonly #storage: StorageLike | null;

  constructor(storage: StorageLike | null) {
    this.#storage = storage;
  }

  get access(): string | null {
    return this.#access;
  }

  /** Epoch ms at which the access token expires (0 if unknown). */
  get accessExpiresAt(): number {
    return this.#expiresAt;
  }

  /** The refresh token. Storage wins when present: another tab may have rotated it. */
  get refresh(): string | null {
    if (this.#storage) {
      try {
        return this.#storage.getItem(REFRESH_KEY);
      } catch {
        /* unreadable storage: use the in-memory copy */
      }
    }
    return this.#refresh;
  }

  set(pair: Pick<TokenPair, 'access_token'> & Partial<TokenPair>): void {
    this.#access = pair.access_token;
    this.#expiresAt = pair.expires_in ? Date.now() + pair.expires_in * 1000 : 0;
    if (pair.refresh_token) {
      this.#refresh = pair.refresh_token;
      try {
        this.#storage?.setItem(REFRESH_KEY, pair.refresh_token);
      } catch {
        /* storage full or blocked: the session just will not survive a reload */
      }
    }
  }

  clear(): void {
    this.#access = null;
    this.#expiresAt = 0;
    this.#refresh = null;
    try {
      this.#storage?.removeItem(REFRESH_KEY);
    } catch {
      /* ignore */
    }
  }
}

/** localStorage when available (not in SSR/tests), else null. */
export function browserStorage(): StorageLike | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}
