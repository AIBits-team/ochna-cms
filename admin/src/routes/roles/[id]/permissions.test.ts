// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { expect, it, vi } from 'vitest';
import { api } from '#lib/api/index.ts';
import { newPermission } from '#lib/permissions.ts';
import { live } from '#lib/stores/live.svelte.ts';
import RolePage from './+page.svelte';

vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn() }));
vi.mock('$app/state', () => ({ page: { params: { id: 'reviewer' } } }));
vi.mock('#lib/stores/auth.svelte.ts', () => ({ auth: { isAdmin: true } }));

it('bulk publish grants and revokes only workflow collections and preserves other grants', async () => {
  const existing = newPermission('plain', 'publish');
  vi.spyOn(api, 'getRole').mockResolvedValue({
    id: 'reviewer', name: 'Reviewer', admin_access: false, app_access: true, description: null
  });
  vi.spyOn(api, 'getPermissions').mockResolvedValue([existing]);
  const save = vi.spyOn(api, 'setPermissions').mockImplementation(async (_, list) => list);
  live.schema = { version: 1, node_id: 'test', collections: [{ name: 'plain', fields: [] }, { name: 'other', fields: [] }] };
  const page = mount(RolePage, { target: document.body });
  try {
    await vi.waitFor(() => expect(document.querySelector('[data-testid="permission-matrix"]')).toBeTruthy());
    const bulk = () => document.querySelector<HTMLInputElement>('[aria-label="Allow publish on all workflow collections"]');
    expect(bulk()).toBeNull();
    live.schema.collections.push({ name: 'post', fields: [], workflow: 'draft_publish' });
    flushSync();
    expect(document.querySelector('[aria-label="Allow publish on plain"]')).toBeNull();
    const submit = () => document.querySelector<HTMLButtonElement>('[data-testid="save-permissions"]')!.click();
    bulk()!.click();
    flushSync();
    submit();
    await vi.waitFor(() => expect(save).toHaveBeenCalledWith('reviewer', [existing, newPermission('post', 'publish')]));
    await vi.waitFor(() => expect(document.querySelector('[data-testid="permissions-saved"]')).toBeTruthy());
    expect(bulk()!.checked).toBe(true);
    bulk()!.click();
    flushSync();
    submit();
    await vi.waitFor(() => expect(save).toHaveBeenLastCalledWith('reviewer', [existing]));
    await vi.waitFor(() => expect(document.querySelector('[data-testid="permissions-saved"]')).toBeTruthy());

    document.querySelector<HTMLInputElement>('[aria-label="Allow publish on post"]')!.click();
    flushSync();
    expect(document.querySelector('.editor-card')).toBeTruthy();
    live.schema.collections = live.schema.collections.filter((c) => c.name !== 'post');
    flushSync();
    expect(document.querySelector('.editor-card')).toBeNull();
    expect(document.querySelector('[data-testid="diff-summary"]')?.textContent).toContain('No unsaved changes');
  } finally {
    await unmount(page);
    live.schema = null;
    vi.restoreAllMocks();
  }
});
