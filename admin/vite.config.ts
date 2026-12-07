import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [
    sveltekit({
      // Static SPA: every route falls back to index.html, rendered client-side.
      adapter: adapter({ pages: 'build', assets: 'build', fallback: 'index.html', strict: false })
    })
  ],
  test: {
    include: ['src/**/*.{test,spec}.ts'],
    environment: 'node'
  }
});
