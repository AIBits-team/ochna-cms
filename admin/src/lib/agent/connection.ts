/**
 * The agent token the panel uses for the selected agent. It is a secret (shown once when minted), so it is kept
 * in `sessionStorage` only: gone when the tab closes, never in `localStorage`, never sent anywhere except the
 * `/mcp` endpoint of the same server.
 */

const KEY = (agentId: string) => `ochna.agent-token.${agentId}`;

export interface KeyValueStore {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

function defaultStore(): KeyValueStore | null {
  try {
    return typeof sessionStorage === 'undefined' ? null : sessionStorage;
  } catch {
    return null;
  }
}

export function loadAgentToken(agentId: string, store: KeyValueStore | null = defaultStore()): string {
  try {
    return store?.getItem(KEY(agentId)) ?? '';
  } catch {
    return '';
  }
}

export function saveAgentToken(agentId: string, token: string, store: KeyValueStore | null = defaultStore()): void {
  try {
    if (token.trim()) store?.setItem(KEY(agentId), token.trim());
    else store?.removeItem(KEY(agentId));
  } catch {
    /* storage unavailable: the token lives for this page only */
  }
}

/** A cheap sanity check before sending: agent tokens look like `ochna_agt_...`. */
export function looksLikeAgentToken(token: string): boolean {
  return /^ochna_agt_[A-Za-z0-9_-]{8,}$/.test(token.trim());
}
