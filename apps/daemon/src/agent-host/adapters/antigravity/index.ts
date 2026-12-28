import { mkdtemp, rm } from "node:fs/promises";
import { join } from "node:path";
import {
  ANTIGRAVITY_ACP_ARGS, type AdapterCapabilities, type ProviderSnapshot, type RuntimeEvent
} from "@orquester/api/agent-chat";
import type { AdapterContext, AdapterFactory } from "../../adapter.ts";
import { AGENT_HOST_DEADLINES } from "../../support/deadline.ts";
import { AsyncEventQueue } from "../codex/event-queue.ts";
import { AcpConnection } from "../grok/acp/connection.ts";
import type { NewSessionResponse, SessionNotification } from "../grok/acp/_generated/schema.ts";
import { AcpRpcError } from "../grok/acp/errors.ts";
import { pendingStatusMessage } from "../pending.ts";
import { AntigravityConfig, DEFAULT_MODEL } from "./config.ts";
import { AntigravitySession, clientInfo, failureMessage, initialize, SIGN_IN } from "./session.ts";

const capabilities: AdapterCapabilities = {
  sessionModelSwitch: "in-session",
  showPlanModeToggle: true,
  reportsContextWindow: true,
  supportsConversationRollback: false,
  supportsSessionFork: false,
  compaction: { type: "slash-command", command: "/compact" }
};

export function pendingAntigravitySnapshot(checkedAt: string): ProviderSnapshot {
  return {
    id: "antigravity", refIds: ["agy"], installed: false, version: null,
    checkedAt, status: "unknown", message: pendingStatusMessage("Antigravity"),
    auth: { status: "unknown" }, models: [DEFAULT_MODEL], slashCommands: [], skills: [], capabilities
  };
}

/** `previous` is the last snapshot known: a check that fails, or that does not `discover`, keeps its models while the CLI's version is the same. */
async function probe(
  context: AdapterContext, signal: AbortSignal, previous: ProviderSnapshot | undefined, discover: boolean
): Promise<ProviderSnapshot> {
  const snapshot = pendingAntigravitySnapshot(context.clock.nowIso());
  const command = await context.resolveBin("agy");
  if (!command) return { ...snapshot, status: "error", message: "Install Antigravity CLI in Settings → Harnesses." };
  snapshot.installed = true;
  // agy can create skill directories or run workspace hooks at session start. Catalog discovery
  // has its own empty working directory and never submits a prompt or receives a tools grant.
  const cwd = await mkdtemp(join(context.tmpDir(), "agy-catalog-"));
  let connection: AcpConnection | undefined;
  try {
    const config = new AntigravityConfig();
    connection = AcpConnection.spawn({
      command, args: ANTIGRAVITY_ACP_ARGS, cwd, clientInfo,
      env: context.buildEnv({ threadId: "agy-catalog", home: { kind: "system", path: "" } }),
      onWarning: message => context.logger.warn(message)
    });
    const child = connection;
    const stop = () => { void child.stop().catch(() => {}); };
    signal.addEventListener("abort", stop, { once: true });
    try {
      signal.throwIfAborted();
      connection.peer.onNotification("session/update", params => config.update((params as SessionNotification).update));
      const init = await initialize(connection);
      snapshot.version = init.version;
      if (!discover) {
        // A periodic auth check never opens a conversation or changes Google's model selection.
        await connection.peer.request("session/list", { cwd }, { timeoutMs: AGENT_HOST_DEADLINES.authProbeMs });
        const same = previous?.version === init.version ? previous : undefined;
        return {
          ...snapshot, status: "ready", message: undefined, auth: { status: "authenticated", label: "Antigravity CLI" },
          models: same?.models ?? [DEFAULT_MODEL], slashCommands: same?.slashCommands ?? []
        };
      }
      const response = await connection.peer.request<NewSessionResponse>("session/new", { cwd, mcpServers: [] },
        { timeoutMs: AGENT_HOST_DEADLINES.authProbeMs });
      if (!response?.sessionId) throw new Error("Missing Antigravity catalog session.");
      config.load(response);
      try {
        await config.discoverLevels(connection.peer, response.sessionId);
      } catch {
        context.logger.warn("Antigravity could not list every model's thinking levels.");
      }
      if (init.capabilities.sessionCapabilities?.close) {
        await connection.peer.request("session/close", { sessionId: response.sessionId },
          { timeoutMs: AGENT_HOST_DEADLINES.interruptChildMs }).catch(() => {});
      }
      return {
        ...snapshot, status: "ready", message: undefined, auth: { status: "authenticated", label: "Antigravity CLI" },
        models: config.models, slashCommands: config.slashCommands
      };
    } finally {
      signal.removeEventListener("abort", stop);
    }
  } catch (error) {
    if (error instanceof AcpRpcError && error.code === -32000) {
      snapshot.auth = { status: "unauthenticated", label: SIGN_IN };
    }
    // The next check compares the version, so one this check could not read stays with the models it belongs to.
    snapshot.version ??= previous?.version ?? null;
    if (previous?.version === snapshot.version) snapshot.models = previous.models;
    return { ...snapshot, status: "error", message: failureMessage(error) };
  } finally {
    await connection?.stop();
    await rm(cwd, { force: true, recursive: true });
  }
}

export const createAntigravityAdapter: AdapterFactory = async context => {
  const sessions = new Map<string, AntigravitySession>();
  const events = new AsyncEventQueue<RuntimeEvent>({ onDrop: count => context.logger.warn(`Antigravity dropped ${count} events`) });
  const shutdown = new AbortController();
  let refreshing: Promise<ProviderSnapshot> | undefined;
  let last: ProviderSnapshot | undefined;
  const get = (threadId: string) => {
    const session = sessions.get(threadId);
    if (!session) throw new Error("Antigravity session is not running.");
    return session;
  };
  let stopping: Promise<void> | undefined;
  const stopAll = () => {
    shutdown.abort();
    return stopping ??= Promise.all([
      ...Array.from(sessions.values(), session => session.stop()), refreshing
    ]).then(() => { events.close(); });
  };
  context.signal.addEventListener("abort", () => { void stopAll().catch(() => {}); }, { once: true });

  return {
    id: "antigravity", capabilities, events,
    refreshSnapshot(input) {
      const signal = AbortSignal.any([shutdown.signal, AbortSignal.timeout(AGENT_HOST_DEADLINES.handshakeMs)]);
      return refreshing ??= probe(context, signal, input?.background ?? last, !input?.background)
        .then(snapshot => last = snapshot)
        .finally(() => { refreshing = undefined; });
    },
    async startSession(input) {
      if (input.box || input.profile || input.home.kind !== "system") {
        throw new Error("Antigravity requires a Global chat and the CLI login on this host.");
      }
      const command = await context.resolveBin("agy");
      if (!command) throw new Error("Install Antigravity CLI in Settings → Harnesses.");
      await sessions.get(input.threadId)?.stop();
      shutdown.signal.throwIfAborted();
      const session = new AntigravitySession(context, input, command, event => events.push(event), () => {
        if (sessions.get(input.threadId) === session) sessions.delete(input.threadId);
      });
      sessions.set(input.threadId, session);
      try {
        return await session.open();
      } catch (error) {
        await session.stop();
        throw new Error(failureMessage(error));
      }
    },
    async sendTurn(input) {
      try {
        return await get(input.threadId).send(input);
      } catch (error) {
        throw new Error(failureMessage(error));
      }
    },
    async interruptTurn(id, turn) { await sessions.get(id)?.interrupt(turn); },
    async respondToApproval(id, request, decision) { get(id).events.respond(request, decision); },
    async respondToUserInput(id, request, answers, options) {
      get(id).events.respond(request, "cancel", options?.cancel ? {} : answers);
    },
    async sessionCatalog(id) {
      const session = sessions.get(id);
      return session ? { slashCommands: session.config.slashCommands, skills: [] } : null;
    },
    async compact(id) {
      await get(id).send({ threadId: id, input: "/compact", interactionMode: "default", attachments: [] });
    },
    async readThread(threadId) { return { threadId, turns: [] }; },
    async rollbackThread() { throw new Error("Antigravity cannot rewind a conversation."); },
    listSessions: () => Array.from(sessions.values(), session => session.snapshot),
    hasSession: id => sessions.has(id),
    async stopSession(id) { await sessions.get(id)?.stop(); },
    stopAll
  };
};
