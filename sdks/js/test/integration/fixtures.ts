import { createClient, type OchnaClient } from '../../src/index.js';
import { adminClient, uid, url } from './env.js';

export const PASSWORD = 'correct horse battery staple 42';

export interface PermissionSpec {
  collection: string;
  action: 'create' | 'read' | 'update' | 'delete';
  fields?: string[] | null;
  filter?: object | null;
  validation?: object | null;
  presets?: object | null;
}

export interface TestUser {
  id: string;
  email: string;
  password: string;
  roleId: string | null;
  /** A client logged in as this user. */
  client: OchnaClient;
}

/** Create a role (or none) with the given permissions and a user holding it. */
export async function createUser(
  admin: OchnaClient,
  opts: { role?: { app_access?: boolean; permissions?: PermissionSpec[] } | null } = {}
): Promise<TestUser> {
  const suffix = uid();
  let roleId: string | null = null;
  const role = opts.role === undefined ? { permissions: [] } : opts.role;
  if (role) {
    const created = await admin.request<{ data: { id: string } }>('POST', '/roles', {
      body: { name: `e2e-role-${suffix}`, app_access: role.app_access ?? false }
    });
    roleId = created.data.id;
    if (role.permissions && role.permissions.length > 0) {
      await admin.request('PUT', `/roles/${roleId}/permissions`, {
        body: role.permissions.map((p) => ({ fields: null, filter: null, validation: null, presets: null, ...p }))
      });
    }
  }
  const email = `user-${suffix}@example.com`;
  const user = await admin.request<{ data: { id: string } }>('POST', '/users', {
    body: { email, password: PASSWORD, ...(roleId ? { role_id: roleId } : {}) }
  });
  const client = createClient({ url: url() });
  await client.auth.login({ email, password: PASSWORD });
  return { id: user.data.id, email, password: PASSWORD, roleId, client };
}

/** Create an API token for a user. Returns the secret. */
export async function createApiToken(
  admin: OchnaClient,
  userId: string,
  extra: { expires_at?: string } = {}
): Promise<{ id: string; token: string }> {
  const res = await admin.request<{ data: { id: string; token: string } }>('POST', '/tokens', {
    body: { name: `e2e-${uid()}`, user_id: userId, ...extra }
  });
  return res.data;
}

export { adminClient };
