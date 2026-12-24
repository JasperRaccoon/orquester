import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import {
  ANTIGRAVITY_ACP_ARGS, ANTIGRAVITY_LOGIN, SESSION_TOOLS_SERVER_NAME,
  type ModelSelection, type ProviderSession, type RuntimeEvent
} from "@orquester/api/agent-chat";
import type { AdapterContext, SendTurnInput, StartSessionInput } from "../../adapter.ts";
import { checkMinimumVersion } from "../../orchestration/version-gate.ts";
import { issueSessionToolsGrant, launchHomeKey, type SessionToolsGrant } from "../../session-tools/index.ts";
import { AGENT_HOST_DEADLINES, withDeadline } from "../../support/deadline.ts";
import { appendAttachmentPathLines, type AttachmentPathLine } from "../attachment-lines.ts";
import { AcpConnection } from "../grok/acp/connection.ts";
import { AcpRpcError, AcpTransportClosedError } from "../grok/acp/errors.ts";
import type {
  AgentCapabilities, ContentBlock, McpServer, NewSessionResponse, PromptCapabilities, PromptResponse, SessionNotification
} from "../grok/acp/_generated/schema.ts";
import { AntigravityConfig } from "./config.ts";
import { AntigravityEvents } from "./events.ts";

export const SIGN_IN = `Sign in to Antigravity on this host with ${ANTIGRAVITY_LOGIN}`;

/** OAuth flows and RPC error data may contain private details. Never relay them to clients or logs. */
export function failureMessage(error: unknown): string {
  if (error instanceof AcpRpcError) {
    if (error.code === -32000) return SIGN_IN;
    if (error.code === -32002) return "Antigravity could not find this conversation in the current CLI profile.";
    if (error.code === -32003 || /RESOURCE_EXHAUSTED|rate.limit|quota/i.test(error.wireMessage)) {
      return "Antigravity's usage limit was reached. Check the plan and quota in the official CLI.";
    }
    return `Antigravity rejected ${error.method} (ACP ${error.code}).`;
  }
  if (error instanceof AcpTransportClosedError) return "The Antigravity CLI connection closed.";
  return error instanceof Error ? error.message : "Antigravity failed.";
}

export async function initialize(connection: AcpConnection) {
  // Google reuses the CLI's login. Never select an interactive OAuth method on a background pipe.
  const init = await connection.handshake({ skipAuthenticate: true });
  if (init?.protocolVersion !== 1 || init.agentInfo?.name !== "Antigravity ACP Server") {
    throw new Error("Expected Google's Antigravity ACP v1 server. Check the agy installation.");
  }
  const version = init.agentInfo.version;
  const gate = checkMinimumVersion({ adapter: "antigravity", version });
  if (!gate.ok) throw new Error(gate.message);
  return { version, capabilities: init.agentCapabilities ?? {} };
}

export const clientInfo = { name: "orquester", version: "0.0.0" };

function sessionParams(cwd: string, capabilities: AgentCapabilities, grant?: SessionToolsGrant) {
  const mcpServers: McpServer[] = [];
  if (grant) {
    mcpServers.push({
      type: "http", name: SESSION_TOOLS_SERVER_NAME, url: grant.url,
      headers: [{ name: "Authorization", value: grant.authorization }]
    });
  }
  const extension = capabilities._meta?.antigravity as { systemPrompt?: { append?: boolean } } | undefined;
  const append = extension?.systemPrompt?.append === true ? grant?.prepared.instructions : undefined;
  return { cwd, mcpServers, ...(append ? { _meta: { antigravity: { systemPrompt: { append } } } } : {}) };
}

async function promptBlocks(context: AdapterContext, input: SendTurnInput, caps: PromptCapabilities) {
  const paths: AttachmentPathLine[] = [];
  const blocks: ContentBlock[] = [];
  let remaining = 50 * 1024 * 1024;
  for (const attachment of input.attachments) {
    const { id, name, mimeType, sizeBytes } = attachment;
    const path = await context.resolveAttachmentPath(input.threadId, id);
    const fits = sizeBytes !== undefined && sizeBytes <= remaining;
    const image = caps.image && attachment.type === "image" && mimeType && /^image\/(bmp|jpeg|png|webp)$/.test(mimeType);
    const audio = caps.audio && mimeType && /^audio\/(aac|flac|mp3|mpeg|mp4|m4a|ogg|wav|webm|x-m4a)$/.test(mimeType)
      && sizeBytes !== undefined && sizeBytes <= 20 * 1024 * 1024;
    const text = mimeType?.startsWith("text/") && sizeBytes !== undefined && sizeBytes <= 1024 * 1024;
    if (fits && mimeType && (image || audio)) {
      blocks.push({ type: image ? "image" : "audio", mimeType, data: await readFile(path, "base64") });
    } else if (fits && caps.embeddedContext && (text || mimeType === "application/pdf")) {
      const uri = pathToFileURL(path).href;
      blocks.push({ type: "resource", resource: {
        uri, mimeType, ...(text ? { text: await readFile(path, "utf8") } : { blob: await readFile(path, "base64") })
      } });
    } else {
      paths.push({ name, path });
      continue;
    }
    remaining -= sizeBytes!;
  }
  const text = appendAttachmentPathLines(input.input, paths);
  if (text) blocks.unshift({ type: "text", text });
  return blocks;
}

function cursorId(cursor: unknown): string | undefined {
  const value = cursor as { schemaVersion?: unknown; sessionId?: unknown } | null;
  if (value?.schemaVersion === 1 && typeof value.sessionId === "string" && value.sessionId.trim()) return value.sessionId;
  return undefined;
}

export class AntigravitySession {
  readonly events: AntigravityEvents;
  readonly config = new AntigravityConfig();
  private readonly connection: AcpConnection;
  private readonly createdAt: string;
  private sessionId = "";
  private grant?: SessionToolsGrant;
  private capabilities: AgentCapabilities = {};
  private selection: ModelSelection;
  private readonly prompts = new Set<Promise<void>>();
  private interrupted = false;
  private fullAccess = false;
  private failure?: { reason: string; message: string };
  private ready = false;
  private stopping?: Promise<void>;

  constructor(
    private readonly context: AdapterContext,
    private readonly input: StartSessionInput,
    command: string,
    push: (event: RuntimeEvent) => void,
    onExit: () => void
  ) {
    this.createdAt = context.clock.nowIso();
    this.selection = input.modelSelection;
    const autoCompactAt = input.autoCompactLimits?.[input.modelSelection.model];
    this.events = new AntigravityEvents(context, input.threadId, push, autoCompactAt);
    this.connection = AcpConnection.spawn({
      command, args: ANTIGRAVITY_ACP_ARGS, clientInfo, cwd: input.cwd,
      env: {
        ...context.buildEnv({ threadId: input.threadId, home: input.home }),
        // Tokens, for the whole process: the selected model's limit (Settings → Agent chat).
        ...(autoCompactAt !== undefined ? { AGY_CLI_AUTO_COMPACT_OVERRIDE: String(autoCompactAt) } : {})
      },
      // Do not log ACP frames. Session setup carries the ephemeral in-chat MCP authorization.
      onWarning: message => this.events.warn(message),
      onExit: () => {
        this.grant?.revoke();
        if (this.ready) {
          this.events.finish(this.interrupted ? { state: "interrupted" } :
            { state: "failed", errorMessage: "Antigravity exited during the turn." });
          if (!this.stopping) this.events.emit({ type: "session.exited", payload: {
            recoverable: true, exitKind: "error", reason: "The Antigravity CLI exited."
          } });
        }
        this.ready = false;
        onExit();
      }
    });
    this.connection.peer.onRequest("session/request_permission", params =>
      this.interrupted || this.stopping
        ? Promise.resolve({ outcome: { outcome: "cancelled" } })
        : this.events.ask(params, this.sessionId, this.fullAccess)
    );
    this.connection.peer.onNotification("session/update", params => {
      const event = params as SessionNotification;
      if (!event?.update || (this.sessionId && event.sessionId !== this.sessionId)) {
        return this.events.warn("Invalid Antigravity session update.");
      }
      if (this.config.update(event.update)) return;
      if (this.ready) this.events.update(event.update);
    });
  }

  get snapshot(): ProviderSession {
    const activeTurnId = this.events.turnId;
    return {
      threadId: this.input.threadId, runtimeMode: this.input.runtimeMode, cwd: this.input.cwd,
      createdAt: this.createdAt, updatedAt: this.context.clock.nowIso(), model: this.config.model ?? this.selection.model,
      status: !this.ready ? "starting" : activeTurnId ? "running" : "ready",
      ...(activeTurnId ? { activeTurnId } : {}),
      ...(this.sessionId ? { resumeCursor: { schemaVersion: 1, sessionId: this.sessionId } } : {})
    };
  }

  async open() {
    const { capabilities } = await initialize(this.connection);
    this.capabilities = capabilities;
    const { threadId, cwd, home, projectPath, resumeCursor } = this.input;
    const tools = await issueSessionToolsGrant(this.context, threadId, {
      agent: "antigravity", home: launchHomeKey(home), project: projectPath ?? cwd
    });
    this.grant = tools.grant;
    if (this.stopping || this.connection.hasExited) {
      this.grant?.revoke();
      throw new Error("Antigravity stopped while opening.");
    }
    if (tools.prepared?.deny.length) throw new Error("Antigravity cannot enforce the requested MCP exclusions.");
    const params = sessionParams(cwd, capabilities, this.grant);
    const resume = cursorId(resumeCursor);
    if (resume && !capabilities.sessionCapabilities?.resume) throw new Error("Update Antigravity to resume this chat.");
    const response = await this.connection.peer.request<NewSessionResponse>(
      resume ? "session/resume" : "session/new", resume ? { ...params, sessionId: resume } : params
    );
    this.sessionId = resume ?? response?.sessionId;
    if (!this.sessionId || typeof this.sessionId !== "string" || (response?.sessionId && response.sessionId !== this.sessionId)) {
      throw new Error("Invalid Antigravity session id.");
    }
    this.config.load(response);
    if (this.stopping || this.connection.hasExited) throw new Error("Antigravity stopped while opening.");
    this.ready = true;
    this.events.emit({ type: "session.started", payload: resume ? { resume: resumeCursor } : {} });
    this.events.emit({ type: "session.state.changed", payload: { state: "ready" } });
    this.events.emit({ type: "thread.started", payload: { providerThreadId: this.sessionId } });
    return this.snapshot;
  }

  async send(input: SendTurnInput) {
    if (!this.ready || this.stopping) throw new Error("Antigravity is not running.");
    const prompt = await promptBlocks(this.context, input, this.capabilities.promptCapabilities ?? {});
    const { peer } = this.connection;
    const selection = input.modelSelection ?? this.selection;
    if (!this.events.turnId) {
      await this.config.apply(peer, this.sessionId, selection, this.input.runtimeMode, input.interactionMode === "plan");
      this.selection = selection;
      this.interrupted = false;
      this.fullAccess = this.input.runtimeMode === "full-access" && input.interactionMode !== "plan";
      this.failure = undefined;
      this.events.turnId = `agy-turn-${this.context.ids.uuid()}`;
      this.events.emit({ type: "turn.started", payload: { model: this.config.model ?? this.selection.model } });
    }
    const turnId = this.events.turnId;
    // agy steers with another prompt. One logical turn can have multiple outstanding RPCs.
    // The host watchdog owns turn liveness, including time spent waiting on a user.
    const result = peer.request<PromptResponse>("session/prompt", { sessionId: this.sessionId, prompt }, { timeoutMs: 0 });
    const done = result.then(
      response => settle(response?.stopReason),
      error => {
        if (error instanceof AcpRpcError && error.code === -32000) {
          this.events.emit({ type: "auth.status", payload: { error: SIGN_IN } });
        }
        settle("error", failureMessage(error));
      }
    );
    const settle = (reason: string, errorMessage?: string) => {
      this.prompts.delete(done);
      if (this.events.turnId !== turnId) return;
      if (reason !== "end_turn" && reason !== "cancelled") {
        this.failure ??= { reason, message: errorMessage ?? `Antigravity stopped (${reason}).` };
      }
      if (this.prompts.size) return;
      if (this.failure && !this.interrupted) {
        this.events.finish({ state: "failed", stopReason: this.failure.reason, errorMessage: this.failure.message });
      } else {
        this.events.finish({
          state: this.interrupted || reason === "cancelled" ? "interrupted" : "completed", stopReason: reason
        });
      }
    };
    this.prompts.add(done);
    return { turnId, resumeCursor: this.snapshot.resumeCursor };
  }

  async interrupt(turnId?: string) {
    if (!this.events.turnId || (turnId && turnId !== this.events.turnId)) return;
    this.interrupted = true;
    this.events.cancelRequests();
    // Flush the parked permission responses before sending cancel.
    await Promise.resolve();
    this.connection.peer.notify("session/cancel", { sessionId: this.sessionId });
    try {
      await withDeadline(Promise.all(this.prompts), { label: "Antigravity cancel", timeoutMs: AGENT_HOST_DEADLINES.cancelMs });
    } catch {
      await this.stop();
    }
  }

  stop(): Promise<void> {
    return this.stopping ??= this.close();
  }

  private async close() {
    this.interrupted = true;
    this.events.cancelRequests();
    this.grant?.revoke();
    await Promise.resolve();
    if (this.events.turnId) this.connection.peer.notify("session/cancel", { sessionId: this.sessionId });
    if (this.sessionId && this.capabilities.sessionCapabilities?.close && !this.connection.hasExited) {
      await this.connection.peer.request("session/close", { sessionId: this.sessionId },
        { timeoutMs: AGENT_HOST_DEADLINES.interruptChildMs }).catch(() => {});
    }
    await this.connection.stop();
  }
}
