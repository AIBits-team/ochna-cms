/**
 * A minimal MCP client over Streamable HTTP (`docs/mcp.md`): enough to list tools and call them with an
 * agent token. Ochna's `/mcp` is stateless, so no `initialize` handshake or session is needed; every
 * request is one JSON-RPC POST answered with one JSON body.
 *
 * The browser never holds a model or an API key: the agent runs OUTSIDE the CMS. This client is what a
 * runner uses to reach Ochna *as the agent*, with the agent's own token (which is capped by its owner's
 * rights, ADR-010), so the server's permission checks, change sets and budgets apply exactly as they do
 * for Claude Code.
 */
import type { FetchLike } from '../api/client';

export const MCP_PROTOCOL_VERSION = '2025-11-25';

export interface McpTool {
  name: string;
  description?: string;
  inputSchema?: unknown;
}

/** The error a tool reports (`isError: true`): the same code and status REST would give. */
export interface ToolFailure {
  code: string;
  message: string;
  status?: number;
  details?: unknown;
}

export type ToolResult = { ok: true; value: Record<string, unknown> } | { ok: false; error: ToolFailure };

export class McpError extends Error {
  constructor(
    message: string,
    readonly status?: number
  ) {
    super(message);
    this.name = 'McpError';
  }
}

export interface McpOptions {
  /** e.g. `http://localhost:8080/mcp`. */
  url: string;
  /** The agent token (`ochna_agt_...`). */
  token: string;
  fetch?: FetchLike;
  timeoutMs?: number;
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);

export class McpClient {
  readonly url: string;
  readonly #token: string;
  readonly #fetch: FetchLike;
  readonly #timeoutMs: number;
  #id = 0;

  constructor(opts: McpOptions) {
    this.url = opts.url;
    this.#token = opts.token;
    this.#fetch = opts.fetch ?? ((input, init) => fetch(input, init));
    this.#timeoutMs = opts.timeoutMs ?? 15_000;
  }

  async #rpc(method: string, params?: unknown): Promise<unknown> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.#timeoutMs);
    let res: Response;
    let text: string;
    try {
      res = await this.#fetch(this.url, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'application/json, text/event-stream',
          'MCP-Protocol-Version': MCP_PROTOCOL_VERSION,
          Authorization: `Bearer ${this.#token}`
        },
        body: JSON.stringify({ jsonrpc: '2.0', id: ++this.#id, method, params }),
        signal: controller.signal
      });
      text = await res.text();
    } catch (e) {
      throw new McpError(controller.signal.aborted ? 'The agent endpoint did not answer in time.' : `Cannot reach the agent endpoint: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      clearTimeout(timer);
    }
    let body: unknown;
    try {
      body = text ? JSON.parse(text) : null;
    } catch {
      throw new McpError(`The agent endpoint answered with something that is not JSON (HTTP ${res.status}).`, res.status);
    }
    if (!res.ok) {
      const err = isObj(body) && isObj(body.error) ? body.error : null;
      const message = typeof err?.message === 'string' ? err.message : `HTTP ${res.status}`;
      if (res.status === 401) throw new McpError(`The agent token was refused: ${message}`, 401);
      if (res.status === 403) throw new McpError(`The agent is not allowed to connect: ${message}`, 403);
      throw new McpError(message, res.status);
    }
    if (isObj(body) && isObj(body.error)) {
      throw new McpError(typeof body.error.message === 'string' ? body.error.message : 'MCP error');
    }
    return isObj(body) ? body.result : undefined;
  }

  async listTools(): Promise<McpTool[]> {
    const result = await this.#rpc('tools/list', {});
    const tools = isObj(result) && Array.isArray(result.tools) ? result.tools : [];
    return tools.filter(isObj).map((t) => ({
      name: String(t.name),
      description: typeof t.description === 'string' ? t.description : undefined,
      inputSchema: t.inputSchema
    }));
  }

  /** Call a tool. A failing tool is a value (`ok: false`), a failing transport throws [`McpError`]. */
  async callTool(name: string, args: Record<string, unknown> = {}): Promise<ToolResult> {
    const result = await this.#rpc('tools/call', { name, arguments: args });
    const r = isObj(result) ? result : {};
    let value: unknown = r.structuredContent;
    if (value === undefined && Array.isArray(r.content)) {
      const first = r.content.find((c) => isObj(c) && typeof c.text === 'string');
      if (isObj(first)) {
        try {
          value = JSON.parse(first.text as string);
        } catch {
          value = { text: first.text };
        }
      }
    }
    if (r.isError === true) {
      const e = isObj(value) && isObj(value.error) ? value.error : {};
      return {
        ok: false,
        error: {
          code: typeof e.code === 'string' ? e.code : 'tool_error',
          message: typeof e.message === 'string' ? e.message : 'The tool failed.',
          status: typeof e.status === 'number' ? e.status : undefined,
          details: e.details
        }
      };
    }
    return { ok: true, value: isObj(value) ? value : {} };
  }
}
