import type { PlanStep } from './types';

/** Base class for everything the client throws. */
export class OchnaError extends Error {
  constructor(message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = new.target.name;
  }
}

/** The request never produced an HTTP response (offline, DNS, CORS, timeout). */
export class NetworkError extends OchnaError {}

/** The server answered, but with a body that does not match the contract. */
export class ProtocolError extends OchnaError {}

/** The server answered with a non-2xx status. */
export class ApiError extends OchnaError {
  readonly status: number;
  readonly body: unknown;
  /** `error.code` from the body, e.g. `validation_error`, `token_expired`. */
  readonly code: string | undefined;
  /** `error.details` from the body (shape depends on the code). */
  readonly details: unknown;

  constructor(
    status: number,
    message: string,
    body?: unknown,
    extra: { code?: string; details?: unknown } = {}
  ) {
    super(message);
    this.status = status;
    this.body = body;
    this.code = extra.code;
    this.details = extra.details;
  }
}

/**
 * 409 carrying a migration plan: the change contains rewrite/destructive steps
 * and must be re-sent with `confirm: true`.
 */
export class ConfirmationRequiredError extends ApiError {
  readonly plan: PlanStep[];

  constructor(plan: PlanStep[], message: string, body?: unknown, code?: string) {
    super(409, message, body, { code });
    this.plan = plan;
  }
}

/** The session is gone (refresh failed, or the server rejected the token). */
export class SessionExpiredError extends ApiError {
  constructor(message = 'Your session has expired. Please sign in again.', body?: unknown) {
    super(401, message, body, { code: 'session_expired' });
  }
}

/** 429 too_many_attempts: the login throttle. `retryAfter` is in seconds. */
export class RateLimitedError extends ApiError {
  readonly retryAfter: number;

  constructor(retryAfter: number, message: string, body?: unknown, details?: unknown) {
    super(429, message, body, { code: 'too_many_attempts', details });
    this.retryAfter = retryAfter;
  }
}

export function isConfirmationRequired(e: unknown): e is ConfirmationRequiredError {
  return e instanceof ConfirmationRequiredError;
}

export function isApiError(e: unknown, status?: number): e is ApiError {
  return e instanceof ApiError && (status === undefined || e.status === status);
}

/** Human readable one-liner for any thrown value. */
export function describeError(e: unknown): string {
  if (e instanceof NetworkError) return `Cannot reach the backend (${e.message})`;
  if (e instanceof RateLimitedError) return `Too many attempts. Try again in ${e.retryAfter} s.`;
  if (e instanceof ApiError) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}
