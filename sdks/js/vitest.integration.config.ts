import { defineConfig } from 'vitest/config';

// Integration tests against a real ochna-server. They are skipped unless OCHNA_E2E_URL is set;
// `pnpm test:e2e` boots PostgreSQL and the server and sets everything up.
export default defineConfig({
  test: {
    include: ['test/integration/**/*.itest.ts'],
    globalSetup: ['test/integration/global-setup.ts'],
    testTimeout: 30_000,
    hookTimeout: 60_000
  }
});
