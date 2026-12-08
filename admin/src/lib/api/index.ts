import { createClient, type FetchLike } from './client';
import { browserStorage, TokenStore } from './tokens';

export * from './client';
export * from './errors';
export * from './tokens';
export * from './types';

const DEFAULT_URL = 'http://localhost:8080';

export const baseUrl: string = import.meta.env.VITE_OCHNA_URL || DEFAULT_URL;

/**
 * Mock mode: an in-memory fake backend replaces the network.
 *  - build time: `VITE_OCHNA_MOCK=1` (what `pnpm dev:mock` and `pnpm build:mock` set)
 *  - dev server only: open any page with `?mock=1` (remembered for the tab; `?mock=0` turns it off)
 * A production build without `VITE_OCHNA_MOCK=1` contains neither the flag check nor the mock code.
 */
function detectMock(): boolean {
  if (import.meta.env.VITE_OCHNA_MOCK === '1') return true;
  if (import.meta.env.DEV && typeof location !== 'undefined') {
    try {
      const flag = new URLSearchParams(location.search).get('mock');
      if (flag === '1') sessionStorage.setItem('ochna.mock', '1');
      if (flag === '0') sessionStorage.removeItem('ochna.mock');
      return sessionStorage.getItem('ochna.mock') === '1';
    } catch {
      return false;
    }
  }
  return false;
}

export const isMock: boolean = detectMock();

// Imported lazily behind build-time constants, so a plain production build drops the mock entirely.
const loadMock = import.meta.env.VITE_OCHNA_MOCK === '1' || import.meta.env.DEV ? () => import('../mock/backend') : null;

const mockFetch: FetchLike | undefined =
  isMock && loadMock ? async (input, init) => (await loadMock()).fakeBackendFetch(input, init) : undefined;

/** Mock mode only: the demo accounts to show on the login page; null otherwise. */
export async function mockCredentials(): Promise<(typeof import('../mock/credentials'))['MOCK_CREDENTIALS'] | null> {
  if (!isMock || !(import.meta.env.VITE_OCHNA_MOCK === '1' || import.meta.env.DEV)) return null;
  return (await import('../mock/credentials')).MOCK_CREDENTIALS;
}

/** Mock mode only: the demo agent's fixed token (a real one is shown once when an administrator mints it). */
export async function mockAgentToken(): Promise<string | null> {
  if (!isMock || !(import.meta.env.VITE_OCHNA_MOCK === '1' || import.meta.env.DEV)) return null;
  return (await import('../mock/credentials')).MOCK_AGENT.token;
}

/** Mock mode only: bump the fake schema version as if someone else changed it. */
export async function simulateRemoteChange(): Promise<void> {
  if (isMock && loadMock) (await loadMock()).simulateRemoteChange();
}

/** Mock mode only: make every access token expire, to exercise the refresh path. */
export async function expireMockAccessTokens(): Promise<void> {
  if (isMock && loadMock) (await loadMock()).expireAccessTokens();
}

/**
 * Where the agent panel reaches the MCP endpoint (`docs/mcp.md`) and how: the fake backend in mock mode,
 * otherwise the browser's fetch against the server's `/mcp`.
 */
export const mcpEndpoint: { url: string; fetch: FetchLike | undefined } = {
  url: `${isMock ? 'http://mock.ochna.invalid' : baseUrl}/mcp`,
  fetch: mockFetch
};

/** The app-wide client: real backend, or the in-memory fake in mock mode. */
export const api = createClient({
  baseUrl: isMock ? 'http://mock.ochna.invalid' : baseUrl,
  fetch: mockFetch,
  tokens: new TokenStore(browserStorage())
});
