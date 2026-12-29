import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";

import type { ApprovalPort, ToolCaller } from "../catalog/contract.ts";
import type { DaemonApi } from "../daemon-api.ts";
import { executeToolCall } from "../executor.ts";

export type ToolOutcome = { ok: true; value: Record<string, unknown>; result: CallToolResult } | { ok: false; code: string; message: string };

/** One tool call through the executor, unpacked: a tool test wraps it with its own caller and approval port. */
export async function callTool(api: DaemonApi, name: string, args: Record<string, unknown>, opts: { caller: ToolCaller; port: ApprovalPort; signal?: AbortSignal }): Promise<ToolOutcome> {
  const result = await executeToolCall({ approvals: opts.port }, { name, arguments: args }, { caller: opts.caller, api, signal: opts.signal ?? new AbortController().signal });
  const content = result.structuredContent as Record<string, unknown>;
  return result.isError ? { ok: false, code: content.code as string, message: content.message as string } : { ok: true, value: content, result };
}
