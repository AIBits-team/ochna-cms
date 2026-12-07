import { OchnaError } from './errors.js';
import type { ClientOptions, InternalRequest } from './http.js';
import { Transport, tokensFromResponse } from './http.js';
import type { ItemsHandle } from './items.js';
import { createItemsHandle } from './items.js';
import type { SchemaSnapshot } from './schema.js';
import type { Tokens } from './storage.js';
import type {
  CollectionName,
  CollectionsMap,
  CreateOf,
  ItemOf,
  RequestOptions,
  UntypedCollections,
  UpdateOf
} from './types.js';

export interface LoginCredentials {
  email: string;
  password: string;
}

/** The user returned by `GET /users/me`. */
export interface CurrentUser {
  id: string;
  email: string;
  first_name: string | null;
  last_name: string | null;
  /** `null` for a user without a role (such a user gets the Public permissions). */
  role: { id: string; name: string } | null;
  /** The role has admin access. */
  admin: boolean;
  /** The role may use the admin app (and read `GET /schema`). */
  app_access: boolean;
}

export interface AuthApi {
  /** Log in with email and password; the tokens are stored and used for later requests. */
  login(credentials: LoginCredentials, options?: RequestOptions): Promise<Tokens>;
  /** Revoke the refresh token on the server and forget the tokens locally (even if the call fails). */
  logout(options?: RequestOptions): Promise<void>;
  /** Refresh the access token now. Concurrent calls share one request. */
  refresh(): Promise<Tokens>;
  /** The authenticated user. Refreshes the access token once if it has expired. */
  me(options?: RequestOptions): Promise<CurrentUser>;
  /** The stored tokens, if any. */
  getTokens(): Promise<Tokens | null>;
  /** Replace the stored tokens (for example after restoring a session), or clear them with `null`. */
  setTokens(tokens: Tokens | null): Promise<void>;
}

export interface SchemaApi {
  /** `GET /schema`: the current schema snapshot (version, node id, collections). */
  get(options?: RequestOptions): Promise<SchemaSnapshot>;
}

export interface OchnaClient<C extends CollectionsMap<C> = UntypedCollections> {
  readonly auth: AuthApi;
  readonly schema: SchemaApi;
  /** A typed handle for one collection. */
  items<K extends CollectionName<C>>(
    collection: K
  ): ItemsHandle<ItemOf<C, K>, CreateOf<C, K>, UpdateOf<C, K>>;
  /** Low-level escape hatch: an authenticated request to any path, returning the parsed JSON body. */
  request<R = unknown>(
    method: InternalRequest['method'],
    path: string,
    init?: { query?: InternalRequest['query']; body?: unknown } & RequestOptions
  ): Promise<R>;
}

/**
 * Create a client. Pass your generated `Collections` type to type items and filters:
 *
 * ```ts
 * import type { Collections } from './ochna.generated';
 * const ochna = createClient<Collections>({ url: 'http://localhost:8080', token });
 * ```
 */
export function createClient<C extends CollectionsMap<C> = UntypedCollections>(
  options: ClientOptions
): OchnaClient<C> {
  const transport = new Transport(options);

  const auth: AuthApi = {
    async login(credentials, requestOptions) {
      const body = await transport.request<unknown>(
        { method: 'POST', path: '/auth/login', body: credentials, auth: false },
        requestOptions
      );
      const tokens = tokensFromResponse(body);
      await transport.storage.set(tokens);
      return tokens;
    },

    async logout(requestOptions) {
      const tokens = await transport.storage.get();
      try {
        if (tokens?.refreshToken) {
          await transport.request<unknown>(
            {
              method: 'POST',
              path: '/auth/logout',
              body: { refresh_token: tokens.refreshToken },
              auth: false
            },
            requestOptions
          );
        }
      } finally {
        await transport.storage.set(null);
      }
    },

    async refresh() {
      await transport.refresh();
      const tokens = await transport.storage.get();
      if (!tokens) throw new OchnaError({ status: 0, code: 'no_refresh_token', message: 'Session ended' });
      return tokens;
    },

    async me(requestOptions) {
      const body = await transport.request<{ data: CurrentUser }>(
        { method: 'GET', path: '/users/me' },
        requestOptions
      );
      return body.data;
    },

    async getTokens() {
      return (await transport.storage.get()) ?? null;
    },

    async setTokens(tokens) {
      await transport.storage.set(tokens);
    }
  };

  const schema: SchemaApi = {
    get: (requestOptions) =>
      transport.request<SchemaSnapshot>({ method: 'GET', path: '/schema' }, requestOptions)
  };

  return {
    auth,
    schema,
    items: (collection) => createItemsHandle(transport, collection),
    request: (method, path, init = {}) => {
      const { query, body, ...requestOptions } = init;
      return transport.request({ method, path, query, body }, requestOptions);
    }
  };
}
