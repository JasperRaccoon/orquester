/** Shared DaemonApi helpers for workflows and MCP, preserving the daemon route gates. */

import { InjectDaemonApi } from "../mcp/daemon-api.ts";

export type { DaemonApi } from "../mcp/daemon-api.ts";
export { ToolError, expectOk } from "../mcp/errors.ts";
export { listSessions, readThread, sendCommand } from "../mcp/reads.ts";
export { turnBaseline } from "../mcp/wait.ts";
export type { TurnBaseline } from "../mcp/wait.ts";
export {
  findAgent,
  loadAgents,
  resolveModelSelection,
  validateAccountId
} from "../mcp/agents.ts";
export type { AgentView } from "../mcp/agents.ts";
export { resolveChatActivity } from "../agent-chat/activity-ladder.ts";

type InternalDaemonApiOptions = Omit<ConstructorParameters<typeof InjectDaemonApi>[0], "authorization">;

/**
 * The daemon's own client of itself: an `InjectDaemonApi` that sends NO authorization header.
 * It must be bound to the always-on unix-socket app (mode `local`) — the HTTP app is
 * hot-reloadable and goes stale, and would answer every call 401 without a bearer anyway. The unix
 * app is built after the services, so the engine receives this late (`workflows.attachApi(api)`).
 */
export function createInternalDaemonApi(opts: InternalDaemonApiOptions): InjectDaemonApi {
  return new InjectDaemonApi({ ...opts, authorization: undefined });
}
