import { NetworkError, OchnaError, TimeoutError, errorFromResponse } from './errors.js';
import type { Tokens, TokenStorage } from './storage.js';
import { MemoryTokenStorage } from './storage.js';
import type { RequestOptions } from './types.js';
import type { QueryValue } from './query.js';
import { buildQueryString } from './query.js';

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export interface ClientOptions {
  /** Base URL of the server, for example `http://localhost:8080`. Relative paths such as `/api` work in browsers. */
  url: string;
  /**
   * A static API token, sent as `Authorization: Bearer <token>`. Used when no user session is
   * stored; it is never refreshed.
   */
  token?: string;
  /** `fetch` implementation. Default: the global `fetch`. */
  fetch?: FetchLike;
  /** Where session tokens are kept. Default: in memory. */
  storage?: TokenStorage;
  /**
   * Called after the access token was refreshed (automatically or via `auth.refresh()`),
   * for example to persist the new tokens. If it throws, the refresh is reported as failed
   * (the new tokens are already stored).
   */
  onTokenRefresh?: (tokens: Tokens) => void | Promise<void>;
  /** Request timeout in milliseconds. Default 30000, `0` disables. */
  timeout?: number;
  /** Headers added to every request. */
  headers?: Record<string, string>;
  /** Refresh the access token once on a 401 `token_expired`. Default `true`. */
  autoRefresh?: boolean;
}

export interface InternalRequest {
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  path: string;
  query?: Record<string, QueryValue>;
  body?: unknown;
  /** Send credentials and refresh on `token_expired`. Default `true`. */
  auth?: boolean;
}

export const DEFAULT_TIMEOUT_MS = 30_000;

interface Wire {
  status: number;
  statusText: string;
  body: unknown;
  ok: boolean;
}

/**
 * The transport: builds requests, attaches credentials, maps errors, applies timeouts and
 * abort signals, and refreshes the access token (single-flight) when it has expired.
 */
export class Transport {
  readonly storage: TokenStorage;
  readonly #baseUrl: string;
  readonly #staticToken: string | undefined;
  readonly #fetch: FetchLike | undefined;
  readonly #timeout: number;
  readonly #headers: Record<string, string>;
  readonly #autoRefresh: boolean;
  readonly #onTokenRefresh: ClientOptions['onTokenRefresh'];
  #refreshing: Promise<void> | undefined;

  constructor(options: ClientOptions) {
    if (typeof options.url !== 'string' || options.url === '') {
      throw new TypeError('createClient: `url` is required');
    }
    if (options.fetch === undefined && typeof globalThis.fetch !== 'function') {
      throw new TypeError('createClient: no global `fetch` found; pass a `fetch` option');
    }
    this.#baseUrl = options.url.replace(/\/+$/, '');
    this.#staticToken = options.token;
    this.#fetch = options.fetch;
    this.#timeout = options.timeout ?? DEFAULT_TIMEOUT_MS;
    this.#headers = options.headers ?? {};
    this.#autoRefresh = options.autoRefresh ?? true;
    this.#onTokenRefresh = options.onTokenRefresh;
    this.storage = options.storage ?? new MemoryTokenStorage();
  }

  /** Perform a request and return the parsed JSON body (`undefined` for an empty body). */
  async request<R>(req: InternalRequest, options: RequestOptions = {}): Promise<R> {
    const useAuth = req.auth ?? true;
    const bearer = useAuth ? await this.#accessToken() : undefined;
    let wire = await this.#send(req, options, bearer);

    if (useAuth && this.#shouldRefresh(wire) && (await this.#refreshAfter401(bearer, wire))) {
      wire = await this.#send(req, options, await this.#accessToken());
    }

    if (!wire.ok) throw errorFromResponse(wire.status, wire.statusText, wire.body);
    return wire.body as R;
  }

  /** Refresh the access token. Concurrent callers share one network request. */
  refresh(): Promise<void> {
    this.#refreshing ??= this.#doRefresh().finally(() => {
      this.#refreshing = undefined;
    });
    return this.#refreshing;
  }

  async #accessToken(): Promise<string | undefined> {
    const tokens = await this.storage.get();
    return tokens?.accessToken ?? this.#staticToken;
  }

  #shouldRefresh(wire: Wire): boolean {
    if (!this.#autoRefresh || wire.status !== 401) return false;
    return errorFromResponse(wire.status, wire.statusText, wire.body).code === 'token_expired';
  }

  /**
   * Handle a 401 `token_expired`. Returns `true` when the request should be retried with the
   * current access token, `false` when there is no session to refresh (a static API token).
   *
   * Refreshes unless another request already did: if the stored access token differs from the
   * one this request used, a refresh has completed since, and refreshing again would burn a
   * (possibly single-use) refresh token for nothing.
   */
  async #refreshAfter401(usedToken: string | undefined, wire: Wire): Promise<boolean> {
    const tokens = await this.storage.get();
    if (!tokens?.refreshToken) return false;
    if (tokens.accessToken !== usedToken) return true;
    try {
      await this.refresh();
    } catch (error) {
      if (error instanceof OchnaError && error.status >= 400 && error.status < 500) {
        // The server rejected the refresh token: report the original 401, refresh error attached.
        throw errorFromResponse(wire.status, wire.statusText, wire.body, { cause: error });
      }
      throw error;
    }
    return true;
  }

  async #doRefresh(): Promise<void> {
    const current = await this.storage.get();
    if (!current?.refreshToken) {
      throw new OchnaError({
        status: 0,
        code: 'no_refresh_token',
        message: 'Cannot refresh: no refresh token is stored'
      });
    }
    let body: unknown;
    try {
      body = await this.request<unknown>({
        method: 'POST',
        path: '/auth/refresh',
        body: { refresh_token: current.refreshToken },
        auth: false
      });
    } catch (error) {
      // A rejected refresh token is final; a network or server failure is not.
      if (error instanceof OchnaError && error.status >= 400 && error.status < 500) {
        await this.storage.set(null);
      }
      throw error;
    }
    const tokens = tokensFromResponse(body, current.refreshToken);
    await this.storage.set(tokens);
    await this.#onTokenRefresh?.(tokens);
  }

  async #send(req: InternalRequest, options: RequestOptions, bearer: string | undefined): Promise<Wire> {
    const url = this.#baseUrl + req.path + (req.query ? buildQueryString(req.query) : '');
    const headers: Record<string, string> = {
      accept: 'application/json',
      ...this.#headers,
      ...options.headers
    };
    if (req.body !== undefined) headers['content-type'] = 'application/json';
    if (bearer !== undefined) headers.authorization = `Bearer ${bearer}`;

    const timeout = options.timeout ?? this.#timeout;
    const outer = options.signal;
    outer?.throwIfAborted();

    const controller = new AbortController();
    const state = { timedOut: false };
    const onAbort = () => {
      controller.abort(outer?.reason);
    };
    outer?.addEventListener('abort', onAbort, { once: true });
    const timer =
      timeout > 0
        ? setTimeout(() => {
            state.timedOut = true;
            controller.abort();
          }, timeout)
        : undefined;

    try {
      const init: RequestInit = { method: req.method, headers, signal: controller.signal };
      if (req.body !== undefined) init.body = JSON.stringify(req.body);
      const doFetch = this.#fetch ?? ((i: string, o?: RequestInit) => globalThis.fetch(i, o));
      // Race against the abort signal too, so a `fetch` that ignores `signal` cannot hang us.
      const aborted = new Promise<never>((_, reject) => {
        controller.signal.addEventListener('abort', () => {
          // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- the abort reason is rethrown as is
          reject(controller.signal.reason);
        });
      });
      aborted.catch(() => undefined);
      const work = (async (): Promise<Wire> => {
        const response = await doFetch(url, init);
        const text = await response.text();
        return {
          status: response.status,
          statusText: response.statusText,
          ok: response.ok,
          body: parseBody(text, response)
        };
      })();
      work.catch(() => undefined);
      return await Promise.race([work, aborted]);
    } catch (error) {
      if (outer?.aborted) throw outer.reason;
      if (state.timedOut) throw new TimeoutError(timeout, { cause: error });
      if (error instanceof OchnaError) throw error;
      throw new NetworkError(`Network request failed: ${describe(error)}`, { cause: error });
    } finally {
      if (timer !== undefined) clearTimeout(timer);
      outer?.removeEventListener('abort', onAbort);
    }
  }
}

function parseBody(text: string, response: Response): unknown {
  if (text === '') return undefined;
  try {
    return JSON.parse(text);
  } catch (cause) {
    if (!response.ok) return undefined; // e.g. an HTML error page from a proxy
    throw new OchnaError(
      {
        status: response.status,
        code: 'invalid_response',
        message: 'The server returned a response that is not valid JSON'
      },
      { cause }
    );
  }
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Read the `{data: {access_token, refresh_token, expires_in}}` body of login and refresh. */
export function tokensFromResponse(body: unknown, previousRefresh?: string): Tokens {
  const data = (body as { data?: Partial<TokenResponse> } | undefined)?.data;
  if (typeof data?.access_token !== 'string') {
    throw new OchnaError({
      status: 0,
      code: 'invalid_response',
      message: 'The server returned no access_token'
    });
  }
  return {
    accessToken: data.access_token,
    // Keep the old refresh token if the server did not rotate it.
    refreshToken: data.refresh_token ?? previousRefresh,
    expiresAt: typeof data.expires_in === 'number' ? Date.now() + data.expires_in * 1000 : undefined
  };
}

interface TokenResponse {
  access_token: string;
  refresh_token?: string;
  expires_in?: number;
}
