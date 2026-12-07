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

  constructor(status: number, message: string, body?: unknown) {
    super(message);
    this.status = status;
    this.body = body;
  }
}

/**
 * 409 carrying a migration plan: the change contains rewrite/destructive steps
 * and must be re-sent with `confirm: true`.
 */
export class ConfirmationRequiredError extends ApiError {
  readonly plan: PlanStep[];

  constructor(plan: PlanStep[], message: string, body?: unknown) {
    super(409, message, body);
    this.plan = plan;
  }
}

export function isConfirmationRequired(e: unknown): e is ConfirmationRequiredError {
  return e instanceof ConfirmationRequiredError;
}

/** Human readable one-liner for any thrown value. */
export function describeError(e: unknown): string {
  if (e instanceof NetworkError) return `Cannot reach the backend (${e.message})`;
  if (e instanceof ApiError) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}
