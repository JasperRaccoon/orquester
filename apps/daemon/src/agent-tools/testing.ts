/** The approval cards a test opens, and the approvals wired as in production for one chat. */

import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TestContext } from "node:test";

import { TOOL_APPROVAL_EVENT_TYPE, type AgentChatToolApprovalEventPayload } from "@orquester/api/agent-chat";

import type { DaemonApi } from "../mcp/daemon-api.ts";
import { executorPorts } from "../mcp/executor.ts";
import { connectExecutor, createAgentToolsRuntime } from "./approval-port.ts";

/** The cards opened and not yet taken, and whoever waits for the next one (event-driven, no polling). */
export class OpenedCards {
  readonly ids: string[] = [];
  readonly waiters: ((id: string) => void)[] = [];

  push(id: string): void {
    const waiter = this.waiters.shift();
    if (waiter) waiter(id);
    else this.ids.push(id);
  }

  next(): Promise<string> {
    return this.ids.length > 0 ? Promise.resolve(this.ids.shift()!) : new Promise((resolve) => this.waiters.push(resolve));
  }
}

/** What `index.ts` wires, for the Claude chat "me" in `projectPath`: the runtime, the cards it opens, and what takes the executor's ports off it. */
export async function connectedRuntime(t: TestContext, api: DaemonApi, projectPath: string) {
  const baseDir = mkdtempSync(join(tmpdir(), "umcp-connected-runtime-"));
  const opened = new OpenedCards();
  const runtime = createAgentToolsRuntime({
    baseDir,
    publish: (_channel, type, payload) => {
      const card = (payload as AgentChatToolApprovalEventPayload).opened;
      if (type === TOOL_APPROVAL_EVENT_TYPE && card) opened.push(card.approvalId);
    },
    onApprovalsChanged: () => {},
    tab: (id) => (id === "me" ? { projectPath } : undefined),
    agentOf: (id) => (id === "me" ? "claude" : null),
    api: () => api,
    logger: { log: () => {}, warn: () => {}, error: () => {} }
  });
  await runtime.load();
  const disconnect = connectExecutor(runtime, executorPorts);
  t.after(async () => {
    disconnect();
    await runtime.shutdown();
    rmSync(baseDir, { recursive: true, force: true });
  });
  return { runtime, opened, disconnect };
}
