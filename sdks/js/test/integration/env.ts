import { createClient, type OchnaClient } from '../../src/index.js';

/** Base URL of the server under test. Without it every integration test is skipped. */
export const E2E_URL = process.env.OCHNA_E2E_URL;
export const enabled = E2E_URL !== undefined && E2E_URL !== '';

/**
 * URL of a second node on the same database whose access tokens live 1 second and refresh
 * tokens 6 seconds (`OCHNA_ACCESS_TOKEN_TTL_SECS=1`, `OCHNA_REFRESH_TOKEN_TTL_SECS=6`). Needed to
 * exercise `token_expired` for real.
 */
export const SHORT_URL = process.env.OCHNA_E2E_SHORT_URL;

export const ADMIN_EMAIL = process.env.OCHNA_E2E_ADMIN_EMAIL ?? 'admin@example.com';
export const ADMIN_PASSWORD = process.env.OCHNA_E2E_ADMIN_PASSWORD ?? 'correct horse battery staple';

export function url(): string {
  if (!E2E_URL) throw new Error('OCHNA_E2E_URL is not set');
  return E2E_URL;
}

export function shortUrl(): string {
  if (!SHORT_URL) {
    throw new Error(
      'OCHNA_E2E_SHORT_URL is not set: start a second node with OCHNA_ACCESS_TOKEN_TTL_SECS=1 and ' +
        'OCHNA_REFRESH_TOKEN_TTL_SECS=6 on the same database (scripts/e2e.mjs does this)'
    );
  }
  return SHORT_URL;
}

export const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** A short random suffix for names that must not collide between test files. */
export function uid(): string {
  return Math.random().toString(36).slice(2, 10);
}

/** Collections created once by `global-setup.ts`. */
export const ARTICLE = 'e2e_article';
export const NOTE = 'e2e_note';

/** A client logged in as the bootstrap administrator. */
export async function adminClient(baseUrl: string = url()): Promise<OchnaClient> {
  const client = createClient({ url: baseUrl });
  await client.auth.login({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD });
  return client;
}
