#!/usr/bin/env node
import { run } from './cli/main.js';

const controller = new AbortController();
for (const sig of ['SIGINT', 'SIGTERM'] as const) {
  process.once(sig, () => {
    controller.abort();
  });
}

process.exitCode = await run(process.argv.slice(2), { signal: controller.signal });
