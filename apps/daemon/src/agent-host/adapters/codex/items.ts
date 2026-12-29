/**
 * Codex adapter — `ThreadItem` → `item.*` classification.
 *
 * T3 classifies on a **substring heuristic over a de-camel-cased type name**
 * (`apps/server/src/provider/Layers/CodexAdapter.ts:633-663`). This file
 * deliberately does not copy that: the generated bindings give us a closed
 * discriminant union, so the switch below ends in `satisfies never` and a
 * protocol release that adds an item type is a **typecheck error** rather than
 * a row silently landing in the wrong bucket (brief).
 *
 * The one thing the heuristic had going for it — never failing at runtime — is
 * preserved by `classifyItem` answering `unknown` plus a warning for a type
 * string this build does not know, so an older host still renders a newer CLI.
 */

import {
  IMAGE_GENERATION_ITEM_TYPE,
  MCP_APP_RESOURCE_SCHEME,
  boundSessionToolData,
  isSessionToolsServerName,
  type CanonicalItemType,
  type RuntimeItemStatus
} from "@orquester/api/agent-chat";

import { asReceived } from "../../support/frame-shape.ts";
import type { CodexProtocol } from "./_generated/index.ts";
import { imageGenerationFailureDetail } from "./image-generation.ts";

export type CodexThreadItem = CodexProtocol.v2.ThreadItem;

export interface ClassifiedItem {
  itemType: CanonicalItemType;
  status?: RuntimeItemStatus;
  title?: string;
  detail?: string;
  /** The slimmed provider payload put on `item.*`'s `data`. */
  data?: unknown;
  /**
   * `data` keeps only a head of the item's output: a command's
   * `aggregatedOutput` past {@link COMMAND_OUTPUT_MAX_BYTES}. Rides the item
   * event as its `truncated`, so no reader takes the head for the whole.
   */
  truncated?: true;
  /** Set when the type string is not in this build's catalogue. */
  unknownType?: string;
}

/**
 * Classify one item. `phase` handling matters: an `agentMessage` whose phase
 * is `commentary` is the running "I'll do X next" narration, not the answer
 * (fixtures README observation 18). Preserve that phase so the timeline can
 * show the narration as assistant text without treating it as the final answer:
 * it is reported as `assistant_message` with the phase in `data.phase`, which
 * is where ingestion reads it (`assistantPhase`, `ingestion/index.ts`).
 * `detail` mirrors it (`detail: "commentary"`) and is dropped as a marker only
 * because it equals `data.phase`. The message text is not forwarded: it is
 * built from `item/agentMessage/delta`. Were `item.text` ever forwarded, it
 * would belong in `data.text`, which ingestion always reads as text.
 */
/**
 * `sessionToolsServer`: the name the session registered OUR server under (`orquester`, or an
 * alternate where the thread's config has its own `orquester`); undefined when unknown (history),
 * then the spelling decides.
 */
export function classifyItem(item: CodexThreadItem, sessionToolsServer?: string): ClassifiedItem {
  // What a row keeps of its item is what the provider sent, not the readable copy of it (`frames.ts`).
  const sent = asReceived(item) as Record<string, unknown>;
  switch (item.type) {
    case "userMessage":
      return { itemType: "user_message" };

    case "hookPrompt":
      // A hook's injected prompt fragment — provider bookkeeping, never a row.
      return { itemType: "unknown" };

    case "agentMessage":
      return {
        itemType: "assistant_message",
        ...(item.phase !== null ? { detail: item.phase } : {}),
        data: {
          phase: sent.phase,
          delivery: sent.delivery,
          questions: sent.questions
        }
      };

    case "functionCallOutput":
      return {
        itemType: "dynamic_tool_call",
        title: item.name,
        data: { name: sent.name, namespace: sent.namespace }
      };

    case "plan":
      return { itemType: "plan", data: { text: sent.text } };

    case "reasoning":
      // Observed with EMPTY summary and content on this CLI even with
      // `-c model_reasoning_summary=detailed`: a reasoning row must tolerate
      // having no text ever (fixtures README observation 18).
      return { itemType: "reasoning" };

    case "commandExecution": {
      // The output arrives whole in `aggregatedOutput`, and for a command that
      // never streams (`item/commandExecution/outputDelta` fired in no capture,
      // fixtures README observation 18) it is the only copy: `detail` is cut to
      // a 180-character preview at ingestion. So the completion keeps it, in
      // `data.item.aggregatedOutput` — where `commandOutputText` and the wire
      // slimmer's `projectCommandData` already read Codex's output — bounded.
      const output =
        item.aggregatedOutput !== null ? boundCommandOutput(item.aggregatedOutput) : null;
      return {
        itemType: "command_execution",
        status: itemStatus(item.status),
        title: item.command,
        ...(item.aggregatedOutput !== null ? { detail: item.aggregatedOutput } : {}),
        ...(output?.truncated === true ? { truncated: true } : {}),
        data: {
          command: sent.command,
          cwd: sent.cwd,
          source: sent.source,
          commandActions: sent.commandActions,
          exitCode: sent.exitCode,
          durationMs: sent.durationMs,
          ...(output !== null ? { item: { aggregatedOutput: output.text } } : {})
        }
      };
    }

    case "fileChange":
      return {
        itemType: "file_change",
        status: itemStatus(item.status),
        title: fileChangeTitle(item.changes ?? []),
        data: { changes: sent.changes }
      };

    case "mcpToolCall": {
      const result = item.result ?? null;
      const ours = sessionToolsServer !== undefined ? item.server === sessionToolsServer : isSessionToolsServerName(item.server);
      return {
        itemType: "mcp_tool_call",
        status: itemStatus(item.status),
        title: `${item.server}: ${item.tool ?? ""}`,
        ...(typeof item.error?.message === "string" ? { detail: item.error.message } : {}),
        data: {
          server: sent.server,
          tool: sent.tool,
          arguments: sent.arguments,
          readOnlyHint: sent.readOnlyHint,
          durationMs: sent.durationMs,
          // A session tool's result carries the reference fields its row
          // renders from, and a call whose tool names an MCP App resource
          // replays its result into the app, so those results are kept;
          // slimming keeps the references and summarises the rest. Other
          // servers' results stay out, as before. An app's result is
          // persisted bounded as a session tool's is (ingestion): no image
          // bytes, base64 blob or oversized string in `events.ndjson` — the
          // model already had it whole.
          ...(result !== null && ours
            ? { result }
            : result !== null && namesMcpAppResource(item)
              ? { result: boundSessionToolData(result) }
              : {}),
          // Provenance where the session knows it: a user's own `orquester` server is never ours.
          ...(sessionToolsServer !== undefined ? { sessionToolsServer: ours } : {})
        }
      };
    }

    case "dynamicToolCall":
      return {
        itemType: "dynamic_tool_call",
        status: itemStatus(item.status),
        title: item.namespace !== null ? `${item.namespace}: ${item.tool ?? ""}` : (item.tool ?? ""),
        data: { tool: sent.tool, namespace: sent.namespace, arguments: sent.arguments }
      };

    case "collabAgentToolCall":
      return {
        itemType: "collab_agent_tool_call",
        status: collabStatus(item.status),
        title: item.tool,
        ...(item.prompt !== null ? { detail: item.prompt } : {}),
        data: {
          tool: sent.tool,
          senderThreadId: sent.senderThreadId,
          receiverThreadIds: sent.receiverThreadIds,
          model: sent.model,
          reasoningEffort: sent.reasoningEffort
        }
      };

    case "subAgentActivity":
      // Codex emits `subAgentActivity {agentPath:"/root"}` ABOUT THE ROOT
      // THREAD; registering that as its own child made threads hang "working"
      // forever. It is a task signal, never a timeline row.
      return {
        itemType: "unknown",
        data: {
          kind: sent.kind,
          agentThreadId: sent.agentThreadId,
          agentPath: sent.agentPath
        }
      };

    case "webSearch":
      return {
        itemType: "web_search",
        title: item.query,
        data: { query: sent.query, action: sent.action }
      };

    case "imageView":
      return {
        itemType: "image_view",
        title: item.path,
        data: { path: sent.path }
      };

    case "sleep":
      return {
        itemType: "unknown",
        title: `sleep ${item.durationMs}ms`,
        data: { durationMs: sent.durationMs }
      };

    case "imageGeneration": {
      // Codex's own image tool: an inline image row.
      // The picture (`result`, base64, or `savedPath`) never rides the event:
      // the session stores a completion's image as an attachment and puts
      // its reference on `data.imageRef` (`image-generation.ts`). Classified
      // here alone — a start, history — the row has no image yet.
      const failed = item.failure !== null || item.status === "failed";
      return {
        itemType: IMAGE_GENERATION_ITEM_TYPE,
        status: failed ? "failed" : item.status === "completed" ? "completed" : "inProgress",
        ...(item.revisedPrompt !== null ? { title: item.revisedPrompt } : {}),
        ...(failed ? { detail: imageGenerationFailureDetail(item.failure) } : {})
      };
    }

    case "enteredReviewMode":
      // Classified and then dropped: the two review types stay in the closed
      // enum exactly as in T3, but nothing starts a review here.
      return { itemType: "review_entered" };

    case "exitedReviewMode":
      return { itemType: "review_exited" };

    case "contextCompaction":
      // The ONLY signal that compaction happened: `thread/compacted` never
      // fires on this CLI (fixtures README observation 8).
      return { itemType: "context_compaction" };

    default: {
      // `satisfies never` proves the 19 generated arms are all handled; a new
      // item type in a newer protocol is a TYPE ERROR here rather than a row
      // silently landing in the wrong bucket.
      item satisfies never;
      const type = (item as { type?: unknown }).type;
      return {
        itemType: "unknown",
        unknownType: typeof type === "string" ? type : "(no type)"
      };
    }
  }
}

/**
 * The most of a command's `aggregatedOutput` a completion stores, in UTF-8
 * bytes: 64 KiB. The fold holds every retained row's payload whole, in the
 * host's memory and in `state.json`, and a call's completion is at most every
 * other row of a window (its start is one too), so this bounds what stored
 * output can add to a thread at about 275 × 64 KiB (≈ 17 MiB) in the parent's
 * window (500 rows + 50 slack) and about 1 100 × 64 KiB (≈ 69 MiB) across
 * agents (2 000 + 200) — the worst case, every call printing past the cap. The
 * wire never carries it: the slimmer cuts the field to its first line.
 * Measured against what the fold already holds, it is about twice the 30 000
 * characters of a Bash call's output Claude Code hands back by default
 * (`BASH_MAX_OUTPUT_LENGTH`), which a Claude completion stores whole.
 */
const COMMAND_OUTPUT_MAX_BYTES = 64 * 1024;

/**
 * `text` whole when its UTF-8 fits {@link COMMAND_OUTPUT_MAX_BYTES}, else its
 * longest head that fits, cut on a character boundary — a surrogate pair is one
 * 4-byte character, a lone surrogate counts as the 3 bytes of the U+FFFD it
 * encodes as — and `truncated`.
 *
 * The head is copied out (a UTF-8 round trip) rather than sliced: V8 keeps a
 * slice's whole source string alive behind it, and the source may be any size —
 * the bound would hold on disk and not in the fold that keeps the row.
 */
function boundCommandOutput(text: string): { text: string; truncated: boolean } {
  if (Buffer.byteLength(text, "utf8") <= COMMAND_OUTPUT_MAX_BYTES) {
    return { text, truncated: false };
  }
  let bytes = 0;
  let end = 0;
  for (const char of text) {
    const codePoint = char.codePointAt(0)!;
    const size = codePoint < 0x80 ? 1 : codePoint < 0x800 ? 2 : codePoint < 0x10000 ? 3 : 4;
    if (bytes + size > COMMAND_OUTPUT_MAX_BYTES) {
      break;
    }
    bytes += size;
    end += char.length;
  }
  return { text: Buffer.from(text.slice(0, end), "utf8").toString("utf8"), truncated: true };
}

function fileChangeTitle(changes: readonly CodexProtocol.v2.FileUpdateChange[]): string {
  if (changes.length === 0) {
    return "file change";
  }
  if (changes.length === 1) {
    return changes[0]!.path;
  }
  return `${changes[0]!.path ?? ""} +${changes.length - 1} more`;
}

/** A status this build does not know says nothing of the row. */
function itemStatus(status: string): RuntimeItemStatus | undefined {
  switch (status) {
    case "inProgress":
    case "completed":
    case "failed":
    case "declined":
      return status;
    default:
      return undefined;
  }
}

/** `interrupted` has no `RuntimeItemStatus` equivalent; it settles as `failed`. */
function collabStatus(status: CodexProtocol.v2.CollabAgentToolCallStatus): RuntimeItemStatus | undefined {
  return status === "interrupted" ? "failed" : itemStatus(status);
}

/** Whether an `mcpToolCall`'s tool names an MCP App (`ui://`) resource, in either field Codex reports it. */
function namesMcpAppResource(item: Extract<CodexThreadItem, { type: "mcpToolCall" }>): boolean {
  const uri = item.appContext?.resourceUri ?? item.mcpAppResourceUri;
  return typeof uri === "string" && uri.startsWith(MCP_APP_RESOURCE_SCHEME);
}
