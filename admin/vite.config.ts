import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { loadEnv } from 'vite';
import { defineConfig } from 'vitest/config';

export default defineConfig(({ mode }) => {
  // `OCHNA_BUILD_DIR` lets the smoke test build a mock-mode copy without touching `build/`.
  const outDir = loadEnv(mode, '.', 'OCHNA_').OCHNA_BUILD_DIR || 'build';
  return {
    plugins: [
      sveltekit({
        // Static SPA: every route falls back to index.html, rendered client-side.
        adapter: adapter({ pages: outDir, assets: outDir, fallback: 'index.html', strict: false })
      })
    ],
    // Component tests run in jsdom (opted in per file) and need Svelte's browser build.
    resolve: mode === 'test' ? { conditions: ['browser'] } : undefined,
    test: {
      include: ['src/**/*.{test,spec}.ts'],
      environment: 'node'
    }
  };
});
