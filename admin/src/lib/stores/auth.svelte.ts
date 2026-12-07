import { api, describeError, type CurrentUser } from '#lib/api/index.ts';

export type AuthStatus = 'loading' | 'anonymous' | 'authenticated';

/** Session state of the admin app. The access token itself lives in the API client (memory only). */
class AuthState {
  status = $state<AuthStatus>('loading');
  user = $state<CurrentUser | null>(null);
  /** Set when the backend could not be reached while resuming the session. */
  bootError = $state<string | null>(null);
  /** Shown on the login page after a forced sign-out ("session expired"). */
  notice = $state<string | null>(null);

  #bootstrapped = false;

  constructor() {
    api.onAuthLost = () => this.#expire();
  }

  get isAdmin(): boolean {
    return this.user?.admin === true;
  }

  /** Can the user open the admin app at all? (`GET /schema` needs app access.) */
  get hasAppAccess(): boolean {
    return this.user?.admin === true || this.user?.app_access === true;
  }

  /** Resume a session from the stored refresh token. Safe to call more than once. */
  async bootstrap(force = false): Promise<void> {
    if (this.#bootstrapped && !force) return;
    this.#bootstrapped = true;
    this.status = 'loading';
    this.bootError = null;
    try {
      const user = await api.restore();
      this.#set(user);
    } catch (e) {
      // The backend is unreachable (or broken): keep the stored tokens and let the user retry.
      this.bootError = describeError(e);
      this.#set(null);
    }
  }

  async login(email: string, password: string): Promise<CurrentUser> {
    const user = await api.login(email, password);
    this.notice = null;
    this.#set(user);
    return user;
  }

  async logout(): Promise<void> {
    await api.logout();
    this.notice = null;
    this.#set(null);
  }

  #expire(): void {
    if (this.status === 'authenticated') this.notice = 'Your session has expired. Please sign in again.';
    this.#set(null);
  }

  #set(user: CurrentUser | null): void {
    this.user = user;
    this.status = user ? 'authenticated' : 'anonymous';
  }
}

export const auth = new AuthState();
