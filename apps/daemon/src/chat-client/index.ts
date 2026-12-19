/** Shared DaemonApi helpers for workflows and MCP, preserving the daemon route gates. */

import type { FastifyInstance } from "fastify";
import type { Broadcaster } from "../broadcaster.ts";
import type { AgentChatService } from "../agent-chat/service.ts";
import { InjectDaemonApi, type DesktopActionPort, type LivePath, type MachineWakeToolPort, type SecretRunsToolPort } from "../mcp/daemon-api.ts";
import type { TemporaryBoxTools } from "../boxes/temporary/tools.ts";
import type { BoxRegistry } from "../boxes/contracts.ts";
import type { TokenBrokerSession } from "../boxes/broker/broker.ts";
import type { DeviceToolsPort } from "../devices/tools-port.ts";
import type { GptImageToolPort } from "../gpt-image/tool-port.ts";

export type { DaemonApi } from "../mcp/daemon-api.ts";
export { ToolError, expectOk } from "../mcp/errors.ts";
export { listSessions, readThread, sendCommand } from "../mcp/reads.ts";
export { turnBaseline } from "../mcp/wait.ts";
export type { TurnBaseline } from "../mcp/wait.ts";
export { assistantTextForTurn } from "../mcp/views.ts";
export {
  findAgent,
  loadAgents,
  resolveModelSelection,
  validateAccountId
} from "../mcp/agents.ts";
export type { AgentView } from "../mcp/agents.ts";
export { resolveChatActivity } from "../agent-chat/activity-ladder.ts";

interface InternalDaemonApiOptions {
  /**
   * Bind to the ALWAYS-ON unix-socket app (`createServer(..., {authRequired: false, mode:
   * "local"})`). Never the HTTP app: it is hot-reloadable (a daemon config change rebuilds it), so
   * a reference to it goes stale, and it requires a bearer this client does not carry.
   */
  app: FastifyInstance;
  broadcaster: Broadcaster;
  /** For attachment uploads and visual pages; `null` answers `HOST_UNAVAILABLE`, as the MCP does. */
  agentChat: (Pick<AgentChatService, "uploadAttachment" | "publishHtmlRender" | "previewHtmlRender"> & Partial<Pick<AgentChatService, "attachmentPath">>) | null;
  /** Getters for a long-lived client: `PUT /api/config/daemon` moves both in place. */
  fsRoot: LivePath;
  workspacesDir: LivePath;
  /** The appdir: `show_image` reads the calling chat's attachments and the temp directories under it. */
  baseDir?: string;
  // boxes: the temporary-box backend behind the box MCP tools' `DaemonApi` operations.
  boxes?: TemporaryBoxTools | null;
  // boxes: which paths live in a box project, for the file reads (absent: all host).
  boxRegistry?: () => BoxRegistry | undefined;
  // boxes: every session, as the token broker reads them (`DaemonApi.boxesOfChat`).
  boxSessions?: () => Iterable<TokenBrokerSession>;
  // Devices: the device service behind the device MCP tools (null while the plugin is off).
  devices?: () => DeviceToolsPort | null;
  // GPT Image: the image service behind generate_image (it refuses while the plugin is off).
  gptImage?: () => GptImageToolPort | null;
  // Desktops: the desktop manager behind desktop_action (abortable, unlike its route).
  desktops?: () => DesktopActionPort;
  // Machines: wake_machine's wake of an Ask-first machine after its card.
  machines?: () => MachineWakeToolPort | null;
  // Secrets: run_with_secrets' runs (null while the plugin is off).
  secretRuns?: () => SecretRunsToolPort | null;
}

/**
 * The daemon's own client of itself: an `InjectDaemonApi` that sends NO authorization header.
 * It must be bound to the always-on unix-socket app (`authRequired: false`) — the HTTP app is
 * hot-reloadable and goes stale, and would answer every call 401 without a bearer anyway. The unix
 * app is built after the services, so the engine receives this late (`workflows.attachApi(api)`).
 */
export function createInternalDaemonApi(opts: InternalDaemonApiOptions): InjectDaemonApi {
  return new InjectDaemonApi({
    app: opts.app,
    authorization: undefined,
    agentChat: opts.agentChat,
    broadcaster: opts.broadcaster,
    fsRoot: opts.fsRoot,
    workspacesDir: opts.workspacesDir,
    ...(opts.baseDir !== undefined ? { baseDir: opts.baseDir } : {}),
    boxes: opts.boxes,
    boxRegistry: opts.boxRegistry,
    boxSessions: opts.boxSessions,
    devices: opts.devices,
    gptImage: opts.gptImage,
    ...(opts.desktops ? { desktops: opts.desktops } : {}),
    ...(opts.machines ? { machines: opts.machines } : {}),
    ...(opts.secretRuns ? { secretRuns: opts.secretRuns } : {})
  });
}
