import { describe, expect, it } from 'vitest';
import { isActivePath, loginUrl, safeNext } from './nav';

describe('safeNext', () => {
  it('accepts local paths including query and hash', () => {
    expect(safeNext('/content/articles?page=2')).toBe('/content/articles?page=2');
    expect(safeNext('/roles/public#x')).toBe('/roles/public#x');
  });
  it('rejects anything that could leave the app', () => {
    for (const bad of ['https://evil.example', '//evil.example', '/\\evil.example', 'javascript:alert(1)', 'content', '', null, undefined]) {
      expect(safeNext(bad as string | null)).toBe('/content');
    }
  });
  it('never loops back to the login page', () => {
    expect(safeNext('/login')).toBe('/content');
    expect(safeNext('/login?next=/x')).toBe('/content');
    expect(safeNext('/loginx')).toBe('/loginx');
  });
  it('takes a custom fallback', () => {
    expect(safeNext(null, '/')).toBe('/');
  });
});

describe('loginUrl', () => {
  it('encodes the target', () => {
    expect(loginUrl('/content/a', '?q=1&x=2')).toBe('/login?next=%2Fcontent%2Fa%3Fq%3D1%26x%3D2');
  });
  it('omits next for the root and the login page', () => {
    expect(loginUrl('/')).toBe('/login');
    expect(loginUrl('/login')).toBe('/login');
  });
});

describe('isActivePath', () => {
  it('matches exactly for the root and by prefix otherwise', () => {
    expect(isActivePath('/', '/')).toBe(true);
    expect(isActivePath('/', '/roles')).toBe(false);
    expect(isActivePath('/roles', '/roles/public')).toBe(true);
    expect(isActivePath('/roles', '/rolesx')).toBe(false);
    expect(isActivePath('/content/a', '/content/a/new')).toBe(true);
  });
});
