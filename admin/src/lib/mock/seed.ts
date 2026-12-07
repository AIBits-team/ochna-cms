/** Demo data of the mock backend: schema, roles, permissions, users and items. */
import { MOCK_CREDENTIALS } from './credentials';
import type { Collection, Item, Permission } from '../api/types';

export interface MockRole {
  id: string;
  name: string;
  description: string;
  admin_access: boolean;
  app_access: boolean;
  is_system: boolean;
  created_at: string;
  updated_at: string;
}

export interface MockAccount {
  id: string;
  email: string;
  password: string | null;
  first_name: string | null;
  last_name: string | null;
  status: 'active' | 'suspended' | 'invited';
  role_id: string | null;
  created_at: string;
  updated_at: string;
  last_login_at: string | null;
}

export interface SeedData {
  collections: Collection[];
  items: Record<string, Item[]>;
  roles: MockRole[];
  permissions: Record<string, Permission[]>;
  users: MockAccount[];
}

export { MOCK_CREDENTIALS } from './credentials';

const T0 = '2026-01-01T09:00:00.000Z';

export const ADMIN_ROLE_ID = '00000000-0000-4000-8000-0000000000a1';
export const EDITOR_ROLE_ID = '00000000-0000-4000-8000-0000000000e1';
export const ADMIN_USER_ID = '00000000-0000-4000-8000-0000000000b1';
export const EDITOR_USER_ID = '00000000-0000-4000-8000-0000000000b2';

/** A deterministic uuid for seeded rows. */
const seedId = (prefix: number, n: number) =>
  `${prefix.toString(16).padStart(8, '0')}-0000-4000-8000-${n.toString(16).padStart(12, '0')}`;

const f = (
  n: number,
  name: string,
  type: Collection['fields'][number]['type'],
  nullable: boolean,
  unique = false,
  def: unknown = null
) => ({ id: seedId(0xf1e1d, n), name, type, nullable, unique, default: def });

export function buildSeed(opts: { items?: boolean } = {}): SeedData {
  const collections: Collection[] = [
    {
      id: seedId(0xc011, 1),
      name: 'articles',
      fields: [
        f(1, 'title', 'string', false),
        f(2, 'slug', 'string', false, true),
        f(3, 'body', 'text', true),
        f(4, 'views', 'integer', false, false, 0),
        f(5, 'price', 'decimal', true),
        f(6, 'featured', 'boolean', false, false, false),
        f(7, 'published_at', 'timestamp', true),
        f(8, 'owner', 'uuid', true),
        f(9, 'meta', 'json', true)
      ]
    },
    {
      id: seedId(0xc011, 2),
      name: 'tags',
      fields: [f(11, 'name', 'string', false, true), f(12, 'color', 'string', true)]
    }
  ];

  const items: Record<string, Item[]> = { articles: [], tags: [] };
  if (opts.items !== false) {
    const topics = ['Rust', 'Postgres', 'Svelte', 'Caching', 'Auth', 'Migrations', 'Filters', 'Roles', 'Tokens', 'Search'];
    for (let i = 1; i <= 57; i++) {
      const topic = topics[i % topics.length];
      const published = i % 4 !== 0;
      items.articles.push({
        id: seedId(0xa17c1e, i),
        created_at: new Date(Date.parse(T0) + i * 3_600_000).toISOString(),
        updated_at: new Date(Date.parse(T0) + i * 3_600_000).toISOString(),
        title: `${topic} notes, part ${i}`,
        slug: `${topic.toLowerCase()}-notes-${i}`,
        body: i % 3 === 0 ? null : `A short text about ${topic.toLowerCase()} (#${i}).`,
        views: (i * 37) % 1000,
        price: i % 5 === 0 ? `${i}.50` : null,
        featured: i % 10 === 0,
        published_at: published ? new Date(Date.parse(T0) + i * 86_400_000).toISOString() : null,
        owner: i % 2 === 0 ? EDITOR_USER_ID : ADMIN_USER_ID,
        meta: i % 6 === 0 ? { tags: [topic.toLowerCase()], rank: i } : null
      });
    }
    ['news', 'howto', 'release', 'opinion', 'guide'].forEach((name, i) => {
      items.tags.push({
        id: seedId(0x7a65, i + 1),
        created_at: T0,
        updated_at: T0,
        name,
        color: ['#c2410c', '#2563eb', '#16a34a', '#9333ea', null][i]
      });
    });
  }

  const roles: MockRole[] = [
    { id: ADMIN_ROLE_ID, name: 'Administrator', description: 'Full access to everything', admin_access: true, app_access: true, is_system: true, created_at: T0, updated_at: T0 },
    { id: EDITOR_ROLE_ID, name: 'Editor', description: 'Writes and edits articles', admin_access: false, app_access: true, is_system: false, created_at: T0, updated_at: T0 }
  ];

  const none = { validation: null, presets: null };
  const permissions: Record<string, Permission[]> = {
    [ADMIN_ROLE_ID]: [],
    [EDITOR_ROLE_ID]: [
      { collection: 'articles', action: 'read', fields: null, filter: null, ...none },
      {
        collection: 'articles',
        action: 'create',
        fields: ['title', 'slug', 'body', 'views', 'price', 'featured', 'published_at', 'meta'],
        filter: null,
        validation: null,
        presets: { owner: '$CURRENT_USER' }
      },
      {
        collection: 'articles',
        action: 'update',
        fields: ['title', 'body', 'featured', 'published_at', 'meta'],
        filter: { owner: { _eq: '$CURRENT_USER' } },
        validation: null,
        presets: null
      },
      { collection: 'tags', action: 'read', fields: null, filter: null, ...none }
    ],
    public: [
      {
        collection: 'articles',
        action: 'read',
        fields: ['title', 'slug', 'body', 'published_at'],
        filter: { published_at: { _nnull: true } },
        ...none
      }
    ]
  };

  const users: MockAccount[] = [
    { id: ADMIN_USER_ID, email: MOCK_CREDENTIALS.admin.email, password: MOCK_CREDENTIALS.admin.password, first_name: 'Ada', last_name: 'Admin', status: 'active', role_id: ADMIN_ROLE_ID, created_at: T0, updated_at: T0, last_login_at: null },
    { id: EDITOR_USER_ID, email: MOCK_CREDENTIALS.editor.email, password: MOCK_CREDENTIALS.editor.password, first_name: 'Eli', last_name: 'Editor', status: 'active', role_id: EDITOR_ROLE_ID, created_at: T0, updated_at: T0, last_login_at: null }
  ];

  return { collections, items, roles, permissions, users };
}
