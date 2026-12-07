/** Navigation helpers (pure). */

export const LOGIN_PATH = '/login';
export const HOME_PATH = '/content';

/**
 * Where to go after signing in. Only same-origin absolute paths are accepted, so a crafted
 * `?next=https://evil.example` or `?next=//evil.example` cannot bounce the user elsewhere.
 */
export function safeNext(next: string | null | undefined, fallback = HOME_PATH): string {
  if (!next || !next.startsWith('/') || next.startsWith('//') || next.startsWith('/\\')) return fallback;
  if (next === LOGIN_PATH || next.startsWith(`${LOGIN_PATH}?`)) return fallback;
  return next;
}

/** `/login?next=…` for a page that needs a session. */
export function loginUrl(path: string, search = ''): string {
  const target = path + search;
  if (target === '/' || target === '' || target === LOGIN_PATH) return LOGIN_PATH;
  return `${LOGIN_PATH}?next=${encodeURIComponent(target)}`;
}

/** Is `href` the current page or a parent of it (for the active nav link)? */
export function isActivePath(href: string, pathname: string): boolean {
  if (href === '/') return pathname === '/';
  return pathname === href || pathname.startsWith(`${href}/`);
}
