import { z } from "zod";
import { headChars, type ApprovalDecision, type ApprovalOption, type RuntimeEvent, type RuntimeEventBase } from "@orquester/api/agent-chat";
import type { AdapterContext } from "../../adapter.ts";
import { shapedFrame, type FrameShape } from "../../support/frame-shape.ts";
import { redactStderr } from "../../support/stderr.ts";
import type { RequestPermissionResponse, SessionUpdate, ToolCallUpdate } from "../grok/acp/_generated/schema.ts";
import { redactAcpFrame } from "../grok/acp/redact.ts";
import { boundRawOutput, boundToolContent, itemTypeFromToolKind, requestTypeFromToolKind } from "../grok/tool-output.ts";

type EventBody<T> = T extends RuntimeEvent ? Omit<T, "threadId" | "eventId" | "createdAt"> : never;
type Body = EventBody<RuntimeEvent>;

const permission = z.object({
  sessionId: z.string(),
  subject: z.object({ type: z.string(), command: z.string().optional() }).nullish(),
  toolCall: z.object({
    toolCallId: z.string().min(1), kind: z.string().nullish(), title: z.string().nullish(),
    rawInput: z.unknown(), content: z.array(z.unknown()).nullish()
  }),
  options: z.array(z.object({ optionId: z.string().min(1), name: z.string(), kind: z.string() })).min(1)
});
const chunk: FrameShape = { content: { type: "string", text: "string" } };
const toolCall: FrameShape = { toolCallId: "string", title: "string", kind: "string", status: "string" };
/** What each update must hold to be read, by `sessionUpdate`. */
const updateShapes: Readonly<Record<string, FrameShape>> = {
  agent_message_chunk: chunk,
  agent_thought_chunk: chunk,
  tool_call: toolCall,
  tool_call_update: toolCall,
  plan: { entries: [{ content: "text", status: "string" }] },
  session_info_update: { title: "string" }
};
const cancelled: RequestPermissionResponse = { outcome: { outcome: "cancelled" } };

interface Pending {
  question: boolean;
  resolve: (decision: ApprovalDecision, answers?: Record<string, unknown>, withdrawn?: boolean) => void;
}

/** One ACP stream per thread. JSON-RPC requests stay parked off the stdout read loop. */
export class AntigravityEvents {
  turnId?: string;
  private assistantId?: string;
  private limitWarned = false;
  private readonly calls = new Map<string, ToolCallUpdate>();
  private readonly pending = new Map<string, Pending>();

  constructor(
    private readonly context: AdapterContext,
    private readonly threadId: string,
    private readonly push: (event: RuntimeEvent) => void,
    /** The user's limit this process compacts at, in tokens. */
    private readonly autoCompactAt?: number
  ) {}

  emit(event: Body) {
    const base: RuntimeEventBase = {
      threadId: this.threadId, eventId: this.context.ids.eventId(), createdAt: this.context.clock.nowIso(),
      ...(this.turnId ? { turnId: this.turnId } : {})
    };
    this.push({ ...base, ...event });
  }

  warn(message: string) {
    this.emit({ type: "runtime.warning", payload: { message } });
  }

  private closeText() {
    if (!this.assistantId) return;
    this.emit({ type: "item.completed", itemId: this.assistantId, payload: { itemType: "assistant_message", status: "completed" } });
    this.assistantId = undefined;
  }

  private tool(update: ToolCallUpdate) {
    this.closeText();
    const itemId = update.toolCallId;
    if (!itemId) return this.warn("Antigravity sent a tool call without an id.");
    const previous = this.calls.get(itemId);
    const call = {
      ...previous, ...update,
      rawOutput: boundRawOutput(update.rawOutput ?? previous?.rawOutput),
      content: boundToolContent(update.content ?? previous?.content) as ToolCallUpdate["content"]
    };
    const done = call.status === "completed" || call.status === "failed";
    if (done) this.calls.delete(itemId);
    else this.calls.set(itemId, call);
    const tool = /^Run mcp_orquester_([a-z][a-z0-9_]{0,47})\??$/.exec(call.title ?? "")?.[1];
    const data = redactAcpFrame({
      rawInput: call.rawInput, rawOutput: call.rawOutput, content: call.content, locations: call.locations,
      ...(tool ? { server: "orquester", tool } : {})
    });
    this.emit({
      type: done ? "item.completed" : previous ? "item.updated" : "item.started", itemId,
      payload: {
        itemType: tool ? "mcp_tool_call" : itemTypeFromToolKind(call.kind ?? undefined),
        title: redactStderr(call.title ?? call.kind ?? "Tool"), data,
        status: call.status === "failed" ? "failed" : done ? "completed" : "inProgress"
      }
    });
  }

  update(received: SessionUpdate) {
    const update = shapedFrame(received, updateShapes[String(received.sessionUpdate)] ?? {}) as unknown as SessionUpdate;
    switch (update.sessionUpdate) {
      case "agent_message_chunk":
      case "agent_thought_chunk": {
        if (update.content?.type !== "text") return this.warn("Unsupported Antigravity message content.");
        if (!update.content.text) return;
        if (update.sessionUpdate === "agent_thought_chunk") {
          this.closeText();
          this.emit({ type: "content.delta", payload: { streamKind: "reasoning_text", delta: update.content.text } });
          return;
        }
        if (!this.assistantId) {
          this.assistantId = this.context.ids.messageId("agy");
          this.emit({ type: "item.started", itemId: this.assistantId, payload: { itemType: "assistant_message", status: "inProgress" } });
        }
        this.emit({ type: "content.delta", itemId: this.assistantId, payload: { streamKind: "assistant_text", delta: update.content.text } });
        return;
      }
      case "tool_call":
      case "tool_call_update":
        return this.tool(update);
      case "plan":
        this.emit({ type: "turn.plan.updated", payload: {
          plan: update.entries.map(entry => ({ step: entry.content, status: entry.status === "in_progress" ? "inProgress" : entry.status ?? "pending" }))
        } });
        return;
      case "session_info_update":
        if (update.title?.trim()) this.emit({ type: "thread.metadata.updated", payload: { name: update.title } });
        return;
      case "usage_update":
        if (Number.isSafeInteger(update.used) && update.used >= 0 && Number.isSafeInteger(update.size) && update.size > 0) {
          const at = this.autoCompactAt;
          this.emit({ type: "thread.token-usage.updated", payload: { usage: {
            usedTokens: update.used, maxTokens: update.size, ...(at !== undefined && at <= update.size ? { autoCompactAtTokens: at } : {})
          } } });
          // Only a running session says how much its model has, and before the first turn it is the default model's.
          if (at !== undefined && at > update.size && update.used > 0 && !this.limitWarned) {
            this.limitWarned = true;
            this.warn(`This model has ${update.size.toLocaleString("en-US")} tokens of context, less than its autocompact limit (${at.toLocaleString("en-US")}). Lower the limit in Settings → Agent chat, or the chat may fill up before it is compacted.`);
          }
        }
        return;
      case "user_message_chunk":
        // Echo of the user's own prompt, already committed by the host.
        return;
      default:
        this.warn(`Unrecognized Antigravity update: ${headChars(redactStderr(String(update.sessionUpdate)), 100)}`);
    }
  }

  ask(params: unknown, sessionId: string, fullAccess: boolean): Promise<RequestPermissionResponse> {
    const parsed = permission.safeParse(params);
    if (!this.turnId || !parsed.success || parsed.data.sessionId !== sessionId) {
      this.warn("Rejected an invalid or out-of-session Antigravity request.");
      return Promise.resolve(cancelled);
    }
    const { toolCall, options, subject } = parsed.data;
    const itemId = toolCall.toolCallId;
    const question = itemId.startsWith("interaction_");
    const requestId = this.context.ids.uuid();
    const tracked = this.calls.get(itemId);
    const requestType = requestTypeFromToolKind(toolCall.kind ?? tracked?.kind ?? undefined);
    const title = toolCall.title || tracked?.title || "Antigravity";
    // The title can be generic even when agy has already streamed the command or path.
    const rawInput = toolCall.rawInput ?? tracked?.rawInput;
    const fields = ["CommandLine", "command_line", "commandLine", "command", "TargetFile", "target_file",
      "AbsolutePath", "absolute_path", "Path", "File", "DirectoryPath"];
    const target = rawInput && typeof rawInput === "object"
      ? fields.map(key => (rawInput as Record<string, unknown>)[key]).find(v => typeof v === "string" && v.trim())
      : undefined;
    const detail = question ? title : subject?.type === "command" && subject.command
      ? subject.command : typeof target === "string" ? target : title;
    // Never upgrade a one-time answer into an "always" rule in Google's CLI.
    const once = options.find(row => row.kind === "allow_once");
    const deny = options.find(row => row.kind === "reject_once");
    if (new Set(options.map(row => row.optionId)).size !== options.length ||
        options.some(row => !row.optionId.trim()) ||
        (question && options.some(row => row.kind === "allow_always" || row.kind === "reject_always"))) {
      this.warn("Rejected ambiguous Antigravity permission options.");
      return Promise.resolve(cancelled);
    }
    // A full-access chat can choose the CLI's single-use approval, never a permanent
    // grant. An interaction is always the user's to answer, including in this mode.
    if (!question && fullAccess && once && options.filter(row => row.kind === "allow_once").length === 1) {
      return Promise.resolve({ outcome: { outcome: "selected", optionId: once.optionId } });
    }
    return new Promise(resolve => {
      this.pending.set(requestId, {
        question,
        resolve: (decision, answers = {}, withdrawn = false) => {
          this.pending.delete(requestId);
          const answer = answers[itemId];
          const value = Array.isArray(answer) && answer.length === 1 ? answer[0] : answer;
          const selected = question
            ? options.find(row => row.optionId === value)
            : decision === "accept" ? once : decision === "decline" ? deny : undefined;
          resolve(selected ? { outcome: { outcome: "selected", optionId: selected.optionId } } : cancelled);
          const end = withdrawn ? { withdrawn: true as const } : {};
          if (question) {
            this.emit({ type: "user-input.resolved", requestId, payload: { answers, ...end } });
          } else {
            this.emit({ type: "request.resolved", requestId, payload: { requestType, decision: selected ? decision : "cancel", ...end } });
          }
        }
      });
      if (question) {
        this.emit({ type: "user-input.requested", requestId, payload: {
          dismissible: false, isBlocking: true, questions: [{
            id: itemId, header: "Question", question: detail, allowCustomAnswer: false,
            options: options.map(row => ({ value: row.optionId, label: row.name || row.optionId, description: "" }))
          }]
        } });
      } else {
        const choices: ApprovalOption[] = [];
        if (once) choices.push({ decision: "accept", label: once.name || "Allow once" });
        if (deny) choices.push({ decision: "decline", label: deny.name || "Deny" });
        choices.push({ decision: "cancel", label: "Cancel" });
        this.emit({ type: "request.opened", requestId, itemId, payload: {
          requestType, dismissible: false, detail: redactStderr(detail), options: choices,
          args: redactAcpFrame(rawInput ?? toolCall.content)
        } });
      }
    });
  }

  respond(requestId: string, decision: ApprovalDecision, answers?: Record<string, unknown>) {
    const pending = this.pending.get(requestId);
    if (!pending || pending.question !== (answers !== undefined)) throw new Error("No matching Antigravity request.");
    pending.resolve(decision, answers);
  }

  cancelRequests() {
    for (const pending of this.pending.values()) pending.resolve("cancel", {}, true);
  }

  finish(payload: Extract<RuntimeEvent, { type: "turn.completed" }>["payload"]) {
    if (!this.turnId) return;
    this.cancelRequests();
    this.closeText();
    for (const toolCallId of this.calls.keys()) this.tool({ toolCallId, status: "failed" });
    this.emit({ type: "turn.completed", payload });
    this.turnId = undefined;
  }
}
