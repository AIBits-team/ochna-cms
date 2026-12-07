import type { FetchLike } from '../src/index.js';

export interface RecordedRequest {
  method: string;
  url: string;
  path: string;
  query: URLSearchParams;
  rawQuery: string;
  headers: Record<string, string>;
  body: unknown;
}

export interface MockReply {
  status?: number;
  body?: unknown;
  /** Raw text instead of JSON. */
  text?: string;
  /** Delay before answering (ms); honours the abort signal. */
  delay?: number;
  /** Reject like a network failure. */
  networkError?: Error;
}

export type Handler = (req: RecordedRequest, n: number) => MockReply | Promise<MockReply>;

export interface MockFetch {
  fetch: FetchLike;
  calls: RecordedRequest[];
}

/** A fetch that answers from `handler`, records every request and honours `AbortSignal`. */
export function mockFetch(handler: Handler): MockFetch {
  const calls: RecordedRequest[] = [];
  const fetch: FetchLike = async (input, init) => {
    const url = new URL(input);
    const headers: Record<string, string> = {};
    for (const [k, v] of Object.entries((init?.headers ?? {}) as Record<string, string>)) {
      headers[k.toLowerCase()] = v;
    }
    const req: RecordedRequest = {
      method: init?.method ?? 'GET',
      url: input,
      path: url.pathname,
      query: url.searchParams,
      rawQuery: url.search,
      headers,
      body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
    };
    calls.push(req);
    const reply = await handler(req, calls.length - 1);
    const signal = init?.signal;
    if (reply.delay) {
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(resolve, reply.delay);
        signal?.addEventListener(
          'abort',
          () => {
            clearTimeout(timer);
            reject(signal.reason as Error);
          },
          { once: true }
        );
      });
    }
    signal?.throwIfAborted();
    if (reply.networkError) throw reply.networkError;
    const status = reply.status ?? 200;
    const text = reply.text ?? (reply.body === undefined ? '' : JSON.stringify(reply.body));
    return new Response(status === 204 ? null : text, {
      status,
      headers: { 'content-type': 'application/json' }
    });
  };
  return { fetch, calls };
}

export const tokenReply = (access: string, refresh = 'r-' + access) => ({
  body: { data: { access_token: access, refresh_token: refresh, expires_in: 900 } }
});

export const expired = { status: 401, body: { error: { code: 'token_expired', message: 'expired' } } };

/** Settle pending microtasks and zero-delay timers. */
export const tick = (ms = 0) => new Promise<void>((r) => setTimeout(r, ms));
