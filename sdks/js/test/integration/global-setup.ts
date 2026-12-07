// Creates the collections every integration test uses (idempotent), before any test file runs.
import { ADMIN_EMAIL, ADMIN_PASSWORD, ARTICLE, E2E_URL, NOTE } from './env.js';

interface FieldDef {
  name: string;
  type: string;
  nullable?: boolean;
  unique?: boolean;
  default?: unknown;
}

export const COLLECTIONS: Record<string, FieldDef[]> = {
  [ARTICLE]: [
    { name: 'title', type: 'string', nullable: false },
    { name: 'slug', type: 'string', unique: true },
    { name: 'body', type: 'text' },
    { name: 'views', type: 'integer', nullable: false, default: 0 },
    { name: 'big', type: 'bigint' },
    { name: 'price', type: 'decimal' },
    { name: 'published', type: 'boolean', nullable: false, default: false },
    { name: 'published_at', type: 'timestamp' },
    { name: 'ref', type: 'uuid' },
    { name: 'meta', type: 'json' },
    { name: 'status', type: 'string', nullable: false, default: 'draft' },
    { name: 'batch', type: 'string' }
  ],
  [NOTE]: [
    { name: 'title', type: 'string', nullable: false },
    { name: 'owner', type: 'uuid' },
    { name: 'status', type: 'string', nullable: false, default: 'draft' },
    { name: 'secret', type: 'text' },
    { name: 'batch', type: 'string' }
  ]
};

export default async function setup(): Promise<void> {
  if (!E2E_URL) return;
  const base = E2E_URL.replace(/\/+$/, '');
  const json = { 'content-type': 'application/json' };
  const login = await fetch(`${base}/auth/login`, {
    method: 'POST',
    headers: json,
    body: JSON.stringify({ email: ADMIN_EMAIL, password: ADMIN_PASSWORD })
  });
  if (!login.ok) throw new Error(`global setup: admin login failed: ${login.status} ${await login.text()}`);
  const token = ((await login.json()) as { data: { access_token: string } }).data.access_token;
  const auth = { ...json, authorization: `Bearer ${token}` };

  const schema = (await (await fetch(`${base}/schema`, { headers: auth })).json()) as {
    collections: { name: string }[];
  };
  const existing = new Set(schema.collections.map((c) => c.name));
  for (const [name, fields] of Object.entries(COLLECTIONS)) {
    if (existing.has(name)) continue;
    const res = await fetch(`${base}/schema/collections`, {
      method: 'POST',
      headers: auth,
      body: JSON.stringify({ name, fields })
    });
    if (!res.ok) throw new Error(`global setup: creating ${name} failed: ${res.status} ${await res.text()}`);
  }
}
