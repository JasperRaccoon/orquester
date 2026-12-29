/** What the AgentChatService tests share: an appdir with a fake agent host the service adopts, and the service's options over it. */

import { createServer, type RequestListener } from "node:http";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { agentHostSocketPath, agentHostTokenPath } from "@orquester/config";

import type { AgentChatServiceOptions } from "./service.ts";

export interface FakeHost {
  appdir: string;
  close(): Promise<void>;
}

/** `/health` as an idle host answers it. */
export const HOST_HEALTH = {
  ok: true,
  protocolVersion: 1,
  hostInstanceId: "host-1",
  liveThreadIds: [],
  activeTurnThreadIds: [],
  pid: 111,
  startedAt: "2026-09-21T00:00:00.000Z"
};

/** `listener` at the REAL socket and token paths of a new appdir, so a service's boot adoption finds it and spawns nothing. */
export async function listenAsHost(listener: RequestListener): Promise<FakeHost> {
  const appdir = await mkdtemp(join(tmpdir(), "orq-chat-service-"));
  await mkdir(join(appdir, "daemon"), { recursive: true });
  await writeFile(agentHostTokenPath(appdir), "test-token\n", { mode: 0o600 });
  const host = createServer(listener);
  // The real host's timeouts (`agent-host/server/http-server.ts`): none. With Node's defaults the fake one would close
  // an idle connection itself after 5 s, and a test waiting on that close would pass whatever the daemon did.
  host.keepAliveTimeout = 0;
  host.headersTimeout = 0;
  host.requestTimeout = 0;
  await new Promise<void>((resolve) => host.listen(agentHostSocketPath(appdir, "linux"), resolve));
  return {
    appdir,
    close: async () => {
      // An upload a test left open would otherwise hold `close` forever.
      host.closeAllConnections();
      await new Promise<void>((resolve) => host.close(() => resolve()));
      await rm(appdir, { recursive: true, force: true });
    }
  };
}

/** A host whose `/health` adds `health()`; `answer` takes every other request: undefined is an empty 200, "drop" cuts the connection. */
export function startFakeHost(
  health: () => Record<string, unknown>,
  answer: (request: { method: string; url: string; body: string }) => { status: number; body: unknown } | "drop" | undefined
): Promise<FakeHost> {
  return listenAsHost((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      const url = req.url ?? "/";
      const reply = url === "/health"
        ? { status: 200, body: { ...HOST_HEALTH, ...health() } }
        : (answer({ method: req.method ?? "GET", url, body: Buffer.concat(chunks).toString("utf8") }) ?? { status: 200, body: {} });
      if (reply === "drop") return void req.socket.destroy();
      res.writeHead(reply.status, { "content-type": "application/json" }).end(JSON.stringify(reply.body));
    });
  });
}

/** The options every service test passes; the tmux refusals keep it from starting or stopping a real host. */
export function baseServiceOptions(appdir: string) {
  return {
    baseDir: appdir,
    platform: "linux",
    cwd: appdir,
    sessionPath: "/usr/bin",
    env: {},
    tmux: {
      hasServiceSession: async () => false,
      listServiceSessions: async () => [],
      killServiceSession: async () => { throw new Error("the fixture must never kill a host"); },
      newServiceSession: async () => { throw new Error("the fixture must adopt the fake host"); }
    },
    broadcaster: { publish: () => undefined },
    push: { notifyStructural: async () => undefined, notifyApprovalNeeded: async () => undefined },
    systemClaudeConfigFile: () => join(appdir, ".claude.json"),
    resolveTrustedProjectDir: async () => null,
    sendAttachment: async (reply) => reply
  } satisfies Partial<AgentChatServiceOptions>;
}
