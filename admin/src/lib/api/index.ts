import { createClient, type FetchLike } from './client';

export * from './client';
export * from './errors';
export * from './types';

const DEFAULT_URL = 'http://localhost:8080';

export const baseUrl: string = import.meta.env.VITE_OCHNA_URL || DEFAULT_URL;
export const isMock: boolean = import.meta.env.VITE_OCHNA_MOCK === '1';

// The mock is imported lazily behind a build-time constant, so a non-mock build
// drops it entirely.
const mockFetch: FetchLike | undefined =
  import.meta.env.VITE_OCHNA_MOCK === '1'
    ? async (input, init) => (await import('../mock/backend')).fakeBackendFetch(input, init)
    : undefined;

/** Mock mode only: bump the fake schema version as if someone else changed it. */
export async function simulateRemoteChange(): Promise<void> {
  if (import.meta.env.VITE_OCHNA_MOCK === '1') {
    (await import('../mock/backend')).simulateRemoteChange();
  }
}

/** The app-wide client: real backend, or the in-memory fake in mock mode. */
export const api = createClient({
  baseUrl: isMock ? 'http://mock.ochna.invalid' : baseUrl,
  fetch: mockFetch
});
