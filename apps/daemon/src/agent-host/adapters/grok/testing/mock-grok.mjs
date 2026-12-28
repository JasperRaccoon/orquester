#!/usr/bin/env node
/**
 * A scripted mock Grok
 * agent.
 *
 * It is a real child process speaking real ACP NDJSON on stdio, launched
 * through the same `support/spawn.ts` path as the CLI, so the adapter's
 * framing, supervision, deadlines and teardown are all exercised without an
 * account or a network call.
 *
 * The scenario comes from `GROK_MOCK_SCENARIO`; every frame it sends is shaped
 * on a real capture under `apps/daemon/test/fixtures/grok/`.
 *
 * Deliberately plain ESM with no imports beyond node: builtins — it must run
 * under a bare `node`, not through tsx.
 */

import { spawn } from "node:child_process";
import { readFileSync, watch } from "node:fs";
import { dirname } from "node:path";

const scenario = process.env.GROK_MOCK_SCENARIO ?? "happy";
const agentVersion = process.env.GROK_MOCK_VERSION ?? "1.0.34";
const sessionId = "01a0c19e-de22-78c0-a72a-7e230ccfbec0";

/**
 * `GROK_MOCK_SCENARIO=replay` plays a recorded capture back
 * (`GROK_MOCK_REPLAY`, an absolute fixture path): the capture's own frames, in
 * its own order, with no frame invented. Every client frame the harness sent
 * is a sync point: when the adapter sends a frame of the same method, the
 * frames the agent sent after it — up to the harness's next frame — are
 * played, a recorded reply's id rewritten to the adapter's. The harness's
 * reply to a request of the agent's (a permission, a question) is one too,
 * met by the adapter's reply to the same request id: the CLI waited for the
 * answer, and so does the replay. A client frame the capture has no match for
 * is answered `{}` (a request) or ignored. Each frame yields to I/O; the
 * capture's outbound sync points determine when replay may continue.
 */
const replay =
  scenario === "replay"
    ? readFileSync(process.env.GROK_MOCK_REPLAY ?? "", "utf8")
        .split("\n")
        .filter((line) => line.trim().length > 0)
        .map((line) => JSON.parse(line))
    : [];
let replayCursor = 0;
/** The capture's own request ids → the adapter's, for the replies. */
const replayIds = new Map();
let replayQueue = Promise.resolve();

function handleReplay(frame) {
  // The adapter answering a request of the agent's: met by the harness's
  // recorded reply to the same request id, if the capture has one.
  const reply = typeof frame.method !== "string" && frame.id !== undefined;
  if (typeof frame.method !== "string" && !reply) {
    return;
  }
  let at = -1;
  for (let index = replayCursor; index < replay.length; index += 1) {
    const entry = replay[index];
    const matches = reply
      ? entry.frame?.method === undefined && entry.frame?.id === frame.id
      : entry.frame?.method === frame.method;
    if (entry.dir === "send" && matches) {
      at = index;
      break;
    }
  }
  if (at === -1) {
    if (frame.id !== undefined && !reply) {
      result(frame.id, {});
    }
    return;
  }
  if (!reply && frame.id !== undefined && replay[at].frame.id !== undefined) {
    replayIds.set(replay[at].frame.id, frame.id);
  }
  let end = at + 1;
  while (end < replay.length && replay[end].dir !== "send") {
    end += 1;
  }
  const window = replay.slice(at + 1, end).filter((entry) => entry.dir === "recv");
  replayCursor = end;
  replayQueue = replayQueue.then(async () => {
    for (const entry of window) {
      await new Promise((resolve) => setImmediate(resolve));
      const out = { ...entry.frame };
      if (out.method === undefined && replayIds.has(out.id)) {
        out.id = replayIds.get(out.id);
      }
      send(out);
    }
  });
}

let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let index = buffer.indexOf("\n");
  while (index !== -1) {
    const line = buffer.slice(0, index).trim();
    buffer = buffer.slice(index + 1);
    if (line.length > 0) {
      try {
        handle(JSON.parse(line));
      } catch {
        // A mock that dies on a bad line is useless for testing resilience.
      }
    }
    index = buffer.indexOf("\n");
  }
});

function send(frame) {
  process.stdout.write(`${JSON.stringify(frame)}\n`);
}

/** Several frames in ONE write, so the adapter reads them in one chunk. */
function sendTogether(frames) {
  process.stdout.write(frames.map((frame) => `${JSON.stringify(frame)}\n`).join(""));
}

function result(id, value) {
  send({ jsonrpc: "2.0", id, result: value });
}

function notify(method, params) {
  send({ jsonrpc: "2.0", method, params });
}

const initializeResult = {
  protocolVersion: 1,
  agentCapabilities: {
    loadSession: true,
    promptCapabilities: { image: false, audio: false, embeddedContext: true },
    sessionCapabilities: { list: {}, resume: {}, close: {} }
  },
  authMethods: [
    { id: "cached_token", name: "cached_token", description: "Cached token" },
    { id: "grok.com", name: "Grok", description: "Sign in with Grok" }
  ],
  _meta: {
    defaultAuthMethodId: "cached_token",
    agentVersion,
    currentWorkingDirectory: process.cwd(),
    modelState: {
      currentModelId: "grok-4.6",
      availableModels: [
        {
          modelId: "grok-4.6",
          name: "Grok 4.6",
          _meta: {
            totalContextTokens: 500000,
            supportsReasoningEffort: true,
            reasoningEffort: "high",
            reasoningEfforts: [
              { id: "high", value: "high", label: "High Effort", default: true },
              { id: "low", value: "low", label: "Low Effort", default: false }
            ]
          }
        },
        { modelId: "grok-4.5", name: "Grok 4.5", _meta: { totalContextTokens: 500000 } }
      ]
    },
    availableCommands: [
      { name: "compact", description: "Compress conversation history", input: { hint: "optional" } },
      { name: "always-approve", description: "Toggle always-approve mode", input: { hint: "on|off" } },
      { name: "context", description: "Show context window usage", input: null }
    ]
  }
};

let promptSeq = 0;

// The `goal` scenario's goal. Every field is a real
// `goal_updated` row's, in its order (fixtures README observation 57); the
// text is invented.
const goalId = "3f6b2c1e-8a4d-4f0b-9c2e-7d5a1b9e0c44";
const goalObjective = "Audit every request handler for cross-clinic data access and fix each hole";

function goalUpdate(fields) {
  return {
    sessionUpdate: "goal_updated",
    goal_id: goalId,
    objective: goalObjective,
    status: "active",
    phase: "executing",
    tokens_used: 0,
    elapsed_ms: 0,
    total_deliverables: 0,
    completed_deliverables: 0,
    total_worker_rounds: 0,
    total_verify_rounds: 0,
    token_baseline: 15509,
    finished_subagent_tokens: 0,
    last_event: "goal_created",
    last_event_timestamp: "2026-09-24T09:00:00.622415836+00:00",
    ...fields
  };
}

const goalRoundOne = {
  tokens_used: 1200000,
  elapsed_ms: 2400000,
  total_worker_rounds: 1,
  last_event: "worker_completed",
  last_event_detail: "Round one: the handlers were inventoried.",
  last_event_timestamp: "2026-09-24T09:40:00.176452626+00:00",
  classifier_runs_attempted: 1,
  classifier_max_runs: 6,
  verifying_completion: true
};

/** What the CLI replays as the goal's user message: a reminder, not the typed `/goal`. */
const goalReminder =
  `<system-reminder>\nA goal has been set: ${goalObjective}\n\n` +
  "You are working directly on this goal across multiple turns. Deliver\n" +
  "EVERYTHING the user asked for yourself — no follow-up questions, no manual\n" +
  "steps left for the user.\n\nStart now.\n</system-reminder>\n\n";

function handle(frame) {
  if (scenario === "replay") {
    handleReplay(frame);
    return;
  }
  const { id, method, params } = frame;

  // The adapter's answer to `_x.ai/ask_user_question`, likewise.
  if (method === undefined && id === QUESTION_REQUEST_ID && frame.result !== undefined) {
    questionAnswer = frame.result;
    if (scenario === "leftover-question-exit") {
      // The CLI ending on its own the moment a user's stop answers its card:
      // its exit lands in the middle of that stop.
      process.exit(0);
    }
    return;
  }

  // The adapter's reply to `session/request_permission` is an ordinary
  // response frame travelling the other way down the same pipe.
  if (method === undefined && id === pendingPermissionId && frame.result !== undefined) {
    const outcome = frame.result.outcome;
    permissionAnswer = outcome?.outcome === "selected" ? outcome.optionId : "cancelled";
    return;
  }

  if (method === "initialize") {
    if (scenario === "no-handshake") {
      return; // Never answers: exercises the handshake deadline.
    }
    result(id, initializeResult);
    return;
  }
  if (method === "authenticate") {
    result(id, { _meta: { auth_mode: "Oidc" } });
    return;
  }
  if (method === "session/new") {
    startHelper();
    if (scenario === "leftover-open-hang") {
      // A session that never opens: the helper is started — the stderr line
      // says so, a test's cue — and `session/new` is never answered.
      process.stderr.write("mock: helper started\n");
      return;
    }
    if (scenario === "leftover-open-crash") {
      // The CLI's word that its MCP servers are booting, as the real CLI
      // sends it before `session/new` answers (fixture 31: `init_progress`
      // 70 ms before the answer) — then nothing: the test kills this CLI.
      notify("_x.ai/mcp/init_progress", { total: 1, connected: 0, sessionId });
      return;
    }
    result(id, { sessionId, models: initializeResult._meta.modelState });
    // The real CLI pushes the full 69-command catalog once a session exists.
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "available_commands_update",
        availableCommands: [
          { name: "compact", description: "Compress conversation history" },
          { name: "always-approve", description: "Toggle always-approve mode" },
          { name: "context", description: "Show context window usage" },
          { name: "loop", description: "Run a loop" }
        ]
      }
    });
    return;
  }
  if (method === "session/load") {
    startHelper();
    if (params.sessionId !== sessionId) {
      send({
        jsonrpc: "2.0",
        id,
        error: { code: -32603, message: "Path not found.", data: { code: "FS_NOT_FOUND" } }
      });
      return;
    }
    if (scenario === "goal") {
      // A goal session's persisted `updates.jsonl`, replayed: the goal's rows
      // come BEFORE its user message, which is the reminder block.
      notify("_x.ai/session/update", {
        sessionId,
        update: goalUpdate({}),
        _meta: { eventId: `${sessionId}-2`, agentTimestampMs: 1790240400622, isReplay: true }
      });
      notify("_x.ai/session/update", {
        sessionId,
        update: goalUpdate({ planning: true }),
        _meta: { eventId: `${sessionId}-3`, agentTimestampMs: 1790240400623, isReplay: true }
      });
      notify("session/update", {
        sessionId,
        update: { sessionUpdate: "user_message_chunk", content: { type: "text", text: goalReminder } },
        _meta: { eventId: `${sessionId}-4`, agentTimestampMs: 1790240400700, isReplay: true }
      });
      notify("_x.ai/session/update", {
        sessionId,
        update: goalUpdate(goalRoundOne),
        _meta: { eventId: `${sessionId}-5`, agentTimestampMs: 1790242800176, isReplay: true }
      });
    }
    // Replay, on the underscore-prefixed channel T3 does not register.
    notify("_x.ai/session/update", {
      sessionId,
      update: { sessionUpdate: "turn_completed", prompt_id: "old", stop_reason: "end_turn" },
      _meta: { isReplay: true }
    });
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "user_message_chunk", content: { type: "text", text: "earlier" } },
      _meta: { isReplay: true }
    });
    result(id, { models: initializeResult._meta.modelState });
    return;
  }
  if (method === "session/set_model") {
    if (scenario === "exit-on-set-model") {
      // The CLI dying after its session opened and before the adapter has
      // announced it: the set_model RPC is never answered.
      process.exit(3);
    }
    if (params.modelId === "grok-build" || params.modelId === "nope") {
      send({ jsonrpc: "2.0", id, error: { code: -32602, message: "Invalid params", data: "unknown model id" } });
      return;
    }
    result(id, { _meta: { model: { Ok: params.modelId } } });
    return;
  }
  if (method === "session/cancel") {
    cancelled = true;
    return;
  }
  // MCP Apps: the CLI's own MCP client, reached by the
  // client→agent extension requests Grok 1.0.46 answers (probed 2026-10-14,
  // `adapters/grok/mcp-apps.ts`): every answer wrapped in `{result: …}`.
  if (method === "_x.ai/mcp/read_resource") {
    if (scenario === "mcp-app-hang") {
      return; // Never answers: a server that hangs on the read.
    }
    // `mcp-app-slow`: a server slower than the 4 s probe deadline, inside the
    // capture's own 15 s one. Deterministic: the answer waits for the test's
    // next `_x.ai/mcp/list`, sent once its mocked clock has passed 4 s.
    const answer = () => result(id, {
      result: {
        contents: [
          {
            uri: params.uri,
            mimeType: "text/html;profile=mcp-app",
            text: "<!doctype html><h1>widget</h1>",
            _meta: { ui: { prefersBorder: true } }
          }
        ]
      }
    });
    if (scenario === "mcp-app-slow") heldReadAnswer = answer;
    else answer();
    return;
  }
  if (method === "_x.ai/mcp/call") {
    // As if the call changed the server's catalog: the CLI's own report of it.
    notify("_x.ai/mcp/tools_changed", { sessionId, serverName: params.server, tools: [] });
    result(id, { result: { content: [{ type: "text", text: `called ${params.tool}` }] } });
    return;
  }
  if (method === "_x.ai/mcp/list") {
    // `mcp-app-slow`'s held read is answered first, as a slow server would.
    if (heldReadAnswer !== null) {
      const held = heldReadAnswer;
      heldReadAnswer = null;
      held();
    }
    result(id, {
      result: {
        servers: [
          {
            name: "apps",
            source: "local",
            type: "stdio",
            command: "",
            session: {
              enabled: true,
              status: "ready",
              tools: [
                {
                  name: "show_widget",
                  description: "Shows a widget",
                  _meta: { ui: { resourceUri: "ui://apps/widget.html", visibility: ["model", "app"] } },
                  enabled: true
                }
              ]
            }
          }
        ],
        sessionMcpResolved: true
      }
    });
    return;
  }
  if (method === "session/prompt") {
    void runPrompt(id, params);
    return;
  }
  if (typeof id === "number" || typeof id === "string") {
    send({ jsonrpc: "2.0", id, error: { code: -32601, message: "Method not found" } });
  }
}

let cancelled = false;
let firstPromptAnswered = false;
/** `mcp-app-slow`: the `_x.ai/mcp/read_resource` answer waiting for its trigger. */
let heldReadAnswer = null;
let pendingPermissionId = null;
let permissionAnswer = null;

/**
 * Answer a prompt with a failure, when the test asks for one: the JSON-RPC
 * error `GROK_MOCK_PROMPT_ERROR_MESSAGE`, or a stop with
 * `GROK_MOCK_STOP_REASON`, which `prompt_complete` names first unless
 * `GROK_MOCK_NO_PROMPT_COMPLETE=1`.
 */
function answeredFailure(id, promptId) {
  const { GROK_MOCK_PROMPT_ERROR_MESSAGE: message, GROK_MOCK_STOP_REASON: stopReason } = process.env;
  if (message !== undefined) {
    send({ jsonrpc: "2.0", id, error: { code: -32603, message } });
  } else if (stopReason !== undefined) {
    if (process.env.GROK_MOCK_NO_PROMPT_COMPLETE !== "1") notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason });
    result(id, { stopReason, _meta: { sessionId, promptId } });
  }
  return message !== undefined || stopReason !== undefined;
}

async function runPrompt(id, params) {
  promptSeq += 1;
  const promptId = `prompt-${promptSeq}`;
  const text = (params.prompt ?? []).map((block) => block.text ?? "").join("");

  notify("_x.ai/queue/changed", {
    sessionId,
    entries: [{ id: promptId, version: 0, kind: "prompt", text, position: 0 }]
  });

  if (scenario === "exit-mid-turn") {
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "wor" } },
      _meta: { totalTokens: 1711, promptId }
    });
    // Exit WITHOUT answering: the adapter owns settling the turn.
    setTimeout(() => process.exit(143), 10);
    return;
  }

  if (scenario === "rate-limit") {
    // T3's rate-limit stop (never captured on 1.0.34, Grok fixtures README
    // observation on error shapes): `prompt_complete` names it first, as
    // every captured stop does, then the RPC result repeats it.
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "rate_limit" });
    result(id, { stopReason: "rate_limit", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "stop-failure") {
    // A failing stop reason (`GROK_MOCK_STOP_REASON`, e.g. `authentication_failed`, which the
    // binary names but no capture holds), with or without the `prompt_complete` that usually
    // precedes the RPC result (`GROK_MOCK_NO_PROMPT_COMPLETE=1`).
    const stopReason = process.env.GROK_MOCK_STOP_REASON ?? "authentication_failed";
    if (process.env.GROK_MOCK_NO_PROMPT_COMPLETE !== "1") notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason });
    result(id, { stopReason, _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "prompt-error") {
    const message = process.env.GROK_MOCK_PROMPT_ERROR_MESSAGE ?? "Prompt failed";
    send({ jsonrpc: "2.0", id, error: { code: -32603, message } });
    return;
  }

  if (
    scenario === "permission" ||
    scenario === "cancel" ||
    scenario === "permission-exit" ||
    scenario === "session-tool-permission"
  ) {
    // `session-tool-permission`: the same ask for a tool of the host's own
    // `orquester` MCP server, as fixture 33 (`33-mcp-use-tool-permission.ndjson`,
    // grok 1.0.46) captured it: the call goes through the `use_tool`
    // meta-tool, is retitled with the qualified name, and the request's
    // `toolCall` carries that title, `rawInput {variant: "UseTool",
    // tool_name, tool_input}` and the `use_tool` vendor block.
    const sessionTool = scenario === "session-tool-permission";
    const useToolMeta = { version: 1, name: "use_tool", kind: "use_tool", namespace: "grok_build", label: "Use Tool", read_only: false };
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "tool_call",
        toolCallId: "call-1",
        title: sessionTool ? "use_tool" : "write",
        rawInput: sessionTool
          ? { tool_name: "orquester__echo", tool_input: { text: "hi" } }
          : { file_path: "/tmp/notes.txt", content: "hello\n" },
        _meta: {
          "x.ai/tool": sessionTool
            ? useToolMeta
            : { version: 1, name: "write", kind: "write", namespace: "opencode", label: "Write", read_only: false }
        }
      },
      _meta: { totalTokens: 22540, promptId }
    });
    if (sessionTool) {
      notify("session/update", {
        sessionId,
        update: {
          sessionUpdate: "tool_call_update",
          toolCallId: "call-1",
          kind: "other",
          title: "orquester__echo",
          locations: [],
          rawInput: { variant: "UseTool", tool_name: "orquester__echo", tool_input: { text: "hi" } },
          _meta: { "x.ai/tool": useToolMeta }
        },
        _meta: { totalTokens: 22540, promptId }
      });
    }
    // Every captured ask (fixtures 03, 04, 05, 09a, 33) opens its own
    // interaction just before the request and resolves it once answered —
    // or cancelled — with `[features] support_permission = true` too.
    const interaction = (sessionUpdate) =>
      notify("_x.ai/session_notification", {
        sessionId,
        update:
          sessionUpdate === "pending_interaction"
            ? { sessionUpdate, tool_call_id: "call-1", kind: "permission" }
            : { sessionUpdate, tool_call_id: "call-1" }
      });
    interaction("pending_interaction");
    const requestId = 9000 + promptSeq;
    pendingPermissionId = requestId;
    send({
      jsonrpc: "2.0",
      id: requestId,
      method: "session/request_permission",
      params: {
        sessionId,
        toolCall: sessionTool
          ? {
              toolCallId: "call-1",
              kind: "other",
              title: process.env.GROK_MOCK_PERMISSION_UNTITLED === "1" ? "use_tool" : "orquester__echo",
              rawInput: { variant: "UseTool", tool_name: "orquester__echo", tool_input: { text: "hi" } },
              _meta: { "x.ai/tool": useToolMeta }
            }
          : {
              toolCallId: "call-1",
              kind: "edit",
              title: "Write `/tmp/notes.txt`",
              rawInput: { variant: "Write", file_path: "/tmp/notes.txt", content: "hello\n" }
            },
        options: sessionTool
          ? [
              { optionId: "always-allow", name: "always allow", kind: "allow_always" },
              { optionId: "allow-once", name: "allow once", kind: "allow_once" },
              { optionId: "reject-once", name: "reject once", kind: "reject_once" }
            ]
          : [
              { optionId: "allow-edits-session", name: "Yes, allow all edits during this session", kind: "allow_always" },
              { optionId: "allow-once", name: "Yes", kind: "allow_once" },
              { optionId: "reject-once", name: "No, and tell Grok what to do differently", kind: "reject_once" }
            ]
      }
    });
    // The process dies with the card open: the adapter settles it itself.
    if (scenario === "permission-exit") {
      setTimeout(() => process.exit(143), 20);
      return;
    }
    // The real CLI settles a cancel WITHOUT waiting for the pending reply.
    if (scenario === "cancel") {
      await waitFor(() => cancelled);
      interaction("interaction_resolved");
      notify("_x.ai/session_notification", {
        sessionId,
        update: { sessionUpdate: "turn_completed", prompt_id: promptId, stop_reason: "cancelled" }
      });
      notify("_x.ai/session/prompt_complete", {
        sessionId,
        promptId,
        stopReason: "cancelled",
        cancellationCategory: "MidTurnAbort"
      });
      result(id, { stopReason: "cancelled", _meta: { sessionId, promptId } });
      return;
    }
    await waitFor(() => permissionAnswer !== null);
    const answer = permissionAnswer;
    permissionAnswer = null;
    interaction("interaction_resolved");
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "tool_call_update",
        toolCallId: "call-1",
        status: answer === "reject-once" ? "failed" : "completed",
        content: [
          {
            type: "content",
            content: {
              type: "text",
              text: answer === "reject-once" ? "User rejected the execution for tool `write`" : "written"
            }
          }
        ]
      },
      _meta: { totalTokens: 22600, promptId }
    });
    const stopReason = answer === "reject-once" ? "cancelled" : "end_turn";
    notify("_x.ai/session/prompt_complete", {
      sessionId,
      promptId,
      stopReason,
      ...(answer === "reject-once" ? { cancellationCategory: "PermissionRejected" } : {})
    });
    result(id, {
      stopReason,
      _meta: {
        sessionId,
        promptId,
        totalTokens: 22600,
        usage: { inputTokens: 100, outputTokens: 20, totalTokens: 120, costUsdTicks: 1_000_000 }
      }
    });
    return;
  }

  if (scenario === "steer-call") {
    // A steer that cuts a call in flight: the first prompt's command never
    // gets a terminal frame after the cancel, as no cut call does (fixtures
    // 05, 23, 31).
    if (promptSeq === 1) {
      notify("session/update", {
        sessionId,
        update: {
          sessionUpdate: "tool_call",
          toolCallId: "call-steer-cut-0",
          title: "run_terminal_command",
          kind: "execute",
          status: "in_progress",
          rawInput: { command: "sleep 30" }
        },
        _meta: { promptId }
      });
      await waitFor(() => cancelled);
      notify("_x.ai/session/prompt_complete", {
        sessionId,
        promptId,
        stopReason: "cancelled",
        cancellationCategory: "MidTurnAbort"
      });
      result(id, { stopReason: "cancelled", _meta: { sessionId, promptId } });
      return;
    }
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "DONE" } },
      _meta: { promptId }
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "steer" || scenario === "steer-tail") {
    if (promptSeq === 1) {
      notify("session/update", {
        sessionId,
        update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "one" } },
        _meta: { totalTokens: 1700, promptId }
      });
      // Answers only once the client cancels — exactly what
      // `05-cancel-with-pending-permission.ndjson` records.
      await waitFor(() => cancelled);
      if (answeredFailure(id, promptId)) {
        firstPromptAnswered = true;
        return;
      }
      if (scenario === "steer-tail") {
        // ACP lets a cancelled prompt flush what it already produced before it
        // answers `cancelled`; the chunk still carries ITS OWN promptId.
        notify("session/update", {
          sessionId,
          update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: " two" } },
          _meta: { totalTokens: 1705, promptId }
        });
      }
      notify("_x.ai/session/prompt_complete", {
        sessionId,
        promptId,
        stopReason: "cancelled",
        cancellationCategory: "MidTurnAbort"
      });
      result(id, { stopReason: "cancelled", _meta: { sessionId, promptId } });
      firstPromptAnswered = true;
      return;
    }
    if (scenario === "steer-tail") {
      // The real CLI queues a prompt behind the running one (fixtures README
      // 19, capture 08): nothing of the steered prompt streams until the
      // cancelled prompt has answered.
      await waitFor(() => firstPromptAnswered);
    }
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "DONE" } },
      _meta: { totalTokens: 2100, promptId }
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, {
      stopReason: "end_turn",
      _meta: {
        sessionId,
        promptId,
        totalTokens: 2100,
        usage: { inputTokens: 40, outputTokens: 4, totalTokens: 44, costUsdTicks: 2_000_000 }
      }
    });
    return;
  }

  if (scenario === "background") {
    // A turn that settles while a background shell keeps running — the state
    // that keeps the Stop button up, with no active turn to interrupt.
    notify("_x.ai/task_backgrounded", {
      sessionId,
      update: {
        sessionUpdate: "task_backgrounded",
        tool_call_id: "call-bg-1",
        task_id: "task-bg-1",
        command: "sleep 600",
        description: "Start sleep 600 in background"
      }
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "open-work" || scenario === "open-work-exit") {
    // A turn that settles with a call still open (a cut call gets no terminal
    // frame, fixture 05) and a background shell running: what Stop, the
    // session's stop and the exit must close — the call before the task.
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "tool_call",
        toolCallId: "call-open-1",
        title: "run_terminal_command",
        rawInput: { command: "sleep 600" },
        _meta: { "x.ai/tool": { version: 1, name: "run_terminal_command", kind: "execute", namespace: "grok_build", label: "Run", read_only: false } }
      },
      _meta: { totalTokens: 1700, promptId }
    });
    notify("_x.ai/task_backgrounded", {
      sessionId,
      update: {
        sessionUpdate: "task_backgrounded",
        tool_call_id: "call-bg-1",
        task_id: "task-bg-1",
        command: "npm run dev",
        description: "dev server"
      }
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    if (scenario === "open-work-exit") {
      setTimeout(() => process.exit(143), 20);
    }
    return;
  }

  if (scenario === "wake-pending-stop") {
    // The CLI finished our prompt and already runs a prompt of its own (it is
    // announced, and its first frame names it) — but our RPC result is not
    // out yet: fixture 20's 15 ms window, held open until the client's Stop.
    // The cancel then ends the CLI's prompt, the one running.
    const wake = "notifications-01a0d913-68c6-71f3-9a84-ffc23e5f43ed";
    sendTogether([
      chunkFrame("WATCHING", promptId),
      turnCompletedFrame(promptId),
      {
        jsonrpc: "2.0",
        method: "_x.ai/queue/changed",
        params: {
          sessionId,
          entries: [],
          runningPromptId: wake,
          runningText: '<monitor-event task_id="task-mon-1">\n[tick watch] tick 1\n</monitor-event>',
          runningKind: "prompt"
        }
      },
      {
        jsonrpc: "2.0",
        method: "_x.ai/session_notification",
        params: {
          sessionId,
          update: { sessionUpdate: "hook_run_started", event_name: "user_prompt_submit", prompt_id: wake, count: 1 }
        }
      },
      readMarkerFrame()
    ]);
    await waitFor(() => cancelled);
    notify("_x.ai/session_notification", {
      sessionId,
      update: { sessionUpdate: "turn_completed", prompt_id: wake, stop_reason: "cancelled" }
    });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "wake-finished-steer" && promptSeq === 2) {
    // The steer's own prompt, run at once: the CLI is idle, the wake over.
    sendTogether([
      {
        jsonrpc: "2.0",
        method: "_x.ai/queue/changed",
        params: { sessionId, entries: [], runningPromptId: promptId, runningKind: "prompt" }
      },
      chunkFrame("steered;", promptId),
      turnCompletedFrame(promptId)
    ]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "wake-held" || scenario === "wake-finished-stop" || scenario === "wake-finished-steer") {
    // The CLI finished our prompt and ran one of its own to its end — a
    // background agent's, `GROK_MOCK_WAKE_CHUNKS` chunks and its
    // `turn_completed` — before our RPC result went out: fixture 20's window,
    // as long as a steer or a `set_model` round trip can make it.
    // `wake-held` answers our prompt right after; the other two only once the
    // client cancels (a Stop, or a steer, after the wake finished).
    const count = Number(process.env.GROK_MOCK_WAKE_CHUNKS ?? "300");
    sendTogether([
      chunkFrame("ours;", promptId),
      turnCompletedFrame(promptId),
      announceFrame(WAKE_ID),
      ...Array.from({ length: count }, (_, index) => chunkFrame(`w${index + 1};`, WAKE_ID)),
      turnCompletedFrame(WAKE_ID),
      readMarkerFrame()
    ]);
    if (scenario !== "wake-held") {
      await waitFor(() => cancelled);
    }
    if (answeredFailure(id, promptId)) {
      return;
    }
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "wake-queued-steer") {
    if (promptSeq === 1) {
      notify("session/update", {
        sessionId,
        update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "one;" } },
        _meta: { totalTokens: 1700, promptId }
      });
      await waitFor(() => cancelled);
      notify("_x.ai/session/prompt_complete", {
        sessionId,
        promptId,
        stopReason: "cancelled",
        cancellationCategory: "MidTurnAbort"
      });
      result(id, { stopReason: "cancelled", _meta: { sessionId, promptId } });
      firstPromptAnswered = true;
      return;
    }
    // The steered prompt queues behind a prompt of the CLI's own — a
    // background agent's end, queued while the first prompt ran — and the CLI
    // runs its queue in order (fixture 08): the wake first, then ours.
    await waitFor(() => firstPromptAnswered);
    sendTogether([
      {
        jsonrpc: "2.0",
        method: "_x.ai/queue/changed",
        params: {
          sessionId,
          entries: [{ id: promptId, version: 0, kind: "prompt", text, position: 0 }],
          runningPromptId: WAKE_ID,
          runningText: "<system-reminder>…</system-reminder>",
          runningKind: "prompt"
        }
      },
      chunkFrame("woke;", WAKE_ID),
      turnCompletedFrame(WAKE_ID),
      {
        jsonrpc: "2.0",
        method: "_x.ai/queue/changed",
        params: { sessionId, entries: [], runningPromptId: promptId, runningKind: "prompt" }
      },
      chunkFrame("steered;", promptId),
      turnCompletedFrame(promptId)
    ]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, {
      stopReason: "end_turn",
      _meta: { sessionId, promptId, usage: { inputTokens: 40, outputTokens: 4, totalTokens: 44 } }
    });
    return;
  }

  if (scenario === "wake-pending-hold" || scenario === "wake-pending-exit") {
    // Our prompt is done and the CLI runs one of its own, but our RPC result
    // never comes: the session stops (`wake-pending-hold`) or the process
    // exits (`wake-pending-exit`) while the wake's frames wait for its turn.
    sendTogether([
      chunkFrame("ours;", promptId),
      turnCompletedFrame(promptId),
      announceFrame(WAKE_ID),
      chunkFrame("w1;", WAKE_ID),
      chunkFrame("w2;", WAKE_ID),
      readMarkerFrame()
    ]);
    if (scenario === "wake-pending-exit") {
      setTimeout(() => process.exit(143), 20);
    }
    return;
  }

  if (scenario === "wake-question") {
    // The CLI finished our prompt and runs one of its own, which asks the user
    // a question (fixture 07b's request) before our RPC result went out —
    // fixture 20's window. Our prompt is answered while the question waits;
    // the wake goes on once the question is answered.
    sendTogether([
      chunkFrame("ours;", promptId),
      turnCompletedFrame(promptId),
      announceFrame(WAKE_ID),
      questionRequestFrame(sessionId)
    ]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    await waitFor(() => questionAnswer !== null);
    sendTogether([chunkFrame(`answered:${JSON.stringify(questionAnswer.answers)};`, WAKE_ID), turnCompletedFrame(WAKE_ID)]);
    return;
  }

  if (scenario === "child-question" || scenario === "child-question-exit") {
    // A subagent's child session asks the user while our prompt runs: the
    // request names the CHILD's session. Our prompt goes on once answered.
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "one;" } },
      _meta: { totalTokens: 1700, promptId }
    });
    send(questionRequestFrame(CHILD_SESSION_ID));
    // The process dies with the question open: the adapter settles it itself.
    if (scenario === "child-question-exit") {
      setTimeout(() => process.exit(143), 20);
      return;
    }
    await waitFor(() => questionAnswer !== null);
    sendTogether([chunkFrame("two;", promptId), turnCompletedFrame(promptId)]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "leftover-question-exit") {
    // A background shell as `leftover` starts one, then a question left open:
    // the user's stop answers it first, and this CLI exits on that answer.
    await startLeftoverShell();
    notify("_x.ai/task_backgrounded", {
      sessionId,
      update: {
        sessionUpdate: "task_backgrounded",
        tool_call_id: "call-bg-1",
        task_id: "task-bg-1",
        command: "sleep 302",
        description: "leftover"
      }
    });
    send(questionRequestFrame(sessionId));
    await waitFor(() => false);
    return;
  }

  if (scenario === "leftover" || scenario === "leftover-exit") {
    // A background shell as the real CLI starts one ({@link startLeftoverShell}),
    // in place before the turn goes on.
    await startLeftoverShell();
    notify("_x.ai/task_backgrounded", {
      sessionId,
      update: {
        sessionUpdate: "task_backgrounded",
        tool_call_id: "call-bg-1",
        task_id: "task-bg-1",
        command: "sleep 302",
        description: "leftover"
      }
    });
    sendTogether([
      chunkFrame(`launch:${process.env.ORQUESTER_AGENT_LAUNCH ?? "none"};`, promptId),
      turnCompletedFrame(promptId)
    ]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    if (scenario === "leftover-exit") {
      // It ends on its own, once the host has recorded its work: the host
      // reads the shell's session off `/proc` while this CLI lives, and an exit
      // a fixed 20 ms after the turn raced that read — under load it lost, and
      // nothing was left recorded for the user's later end.
      await leftoverWorkRecorded();
      process.exit(143);
    }
    return;
  }

  if (scenario === "question") {
    // Our own prompt asks the user (fixture 07b's request, in the parent's
    // session) and goes on once answered, echoing the WHOLE reply it got — so
    // a test reads exactly what reached the CLI: an answer, or a cancel.
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "one;" } },
      _meta: { totalTokens: 1700, promptId }
    });
    send(questionRequestFrame(sessionId));
    await waitFor(() => questionAnswer !== null);
    sendTogether([chunkFrame(`reply:${JSON.stringify(questionAnswer)};`, promptId), turnCompletedFrame(promptId)]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "wake-auto-permission") {
    // A waiting wake's tool asks for permission — under full-access, answered
    // by the adapter itself, no card — while our RPC result is still out.
    sendTogether([
      chunkFrame("ours;", promptId),
      turnCompletedFrame(promptId),
      announceFrame(WAKE_ID),
      chunkFrame("w1;", WAKE_ID),
      {
        jsonrpc: "2.0",
        id: 9100,
        method: "session/request_permission",
        params: {
          sessionId,
          toolCall: { toolCallId: "call-w-1", kind: "execute", title: "Run `ls`", rawInput: { command: "ls" } },
          options: [
            { optionId: "allow-once", name: "Yes", kind: "allow_once" },
            { optionId: "reject-once", name: "No", kind: "reject_once" }
          ]
        }
      },
      chunkFrame("w2;", WAKE_ID),
      turnCompletedFrame(WAKE_ID),
      readMarkerFrame()
    ]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "wake-spawn-reorder") {
    // A woken parent spawns a subagent while our RPC result is still out, as
    // fixture 16's parent does: the call names the wake, and the
    // `subagent_spawned` right after it names none (only `parent_prompt_id`).
    const call = "call-a00d2553-adc5-48f4-9181-4a66616fc94f-0";
    const child = "01a0d90e-56c2-78d2-9a27-2d007429d0aa";
    sendTogether([
      turnCompletedFrame(promptId),
      announceFrame(WAKE_ID),
      {
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId,
          update: {
            sessionUpdate: "tool_call",
            toolCallId: call,
            title: "spawn_subagent",
            rawInput: { description: "check it", prompt: "Check it.", subagent_type: "general-purpose", background: true },
            _meta: {
              "x.ai/tool": { version: 1, name: "spawn_subagent", kind: "task", namespace: "grok_build", label: "Subagent", read_only: false },
              subagentBackground: true
            }
          },
          _meta: { totalTokens: 1800, promptId: WAKE_ID }
        }
      },
      {
        jsonrpc: "2.0",
        method: "_x.ai/session_notification",
        params: {
          sessionId,
          update: {
            sessionUpdate: "subagent_spawned",
            subagent_id: child,
            child_session_id: child,
            parent_session_id: sessionId,
            parent_prompt_id: WAKE_ID,
            subagent_type: "general-purpose",
            description: "check it",
            effective_context_source: "new"
          }
        }
      },
      turnCompletedFrame(WAKE_ID),
      readMarkerFrame()
    ]);
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, { stopReason: "end_turn", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "wake-steer" && promptSeq === 2) {
    // The adapter's steer of the woken turn: an ordinary prompt of ours.
    notify("session/update", {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "steered" } },
      _meta: { totalTokens: 2100, promptId }
    });
    notify("_x.ai/session_notification", {
      sessionId,
      update: { sessionUpdate: "turn_completed", prompt_id: promptId, stop_reason: "end_turn" }
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn" });
    result(id, {
      stopReason: "end_turn",
      _meta: { sessionId, promptId, usage: { inputTokens: 40, outputTokens: 4, totalTokens: 44 } }
    });
    return;
  }

  if (scenario === "slow") {
    // Answers only after a cancel arrives; otherwise it runs forever, which
    // is what the liveness watchdog is for.
    await waitFor(() => cancelled);
    if (answeredFailure(id, promptId)) {
      send(readMarkerFrame());
      return;
    }
    result(id, { stopReason: "cancelled", _meta: { sessionId, promptId } });
    return;
  }

  if (scenario === "self-resolve") {
    // What the CLI does for a tool under `--always-approve`, `--permission-mode
    // auto` — or with `support_permission` off: it opens and resolves its own
    // interaction 6 ms apart and never asks the client (observation 5).
    notify("_x.ai/session_notification", {
      sessionId,
      update: { sessionUpdate: "pending_interaction", tool_call_id: `call-${promptSeq}`, kind: "permission" }
    });
    notify("_x.ai/session_notification", {
      sessionId,
      update: { sessionUpdate: "interaction_resolved", tool_call_id: `call-${promptSeq}` }
    });
  }

  if (scenario === "goal") {
    // The whole goal runs inside this one prompt turn. Its frames go out on
    // every private-channel spelling the adapter registers — the last one
    // LIVE on the replay method name — and the completion twice, verbatim.
    notify("_x.ai/session_notification", {
      sessionId,
      update: goalUpdate({}),
      _meta: { eventId: `${sessionId}-g1`, agentTimestampMs: 1790240400622 }
    });
    // The rest of a goal run's private traffic (fixtures README observation
    // 58): the goal engine's planner as a subagent, a transport retry, and a
    // compaction checkpoint — real shapes, invented ids.
    const planner = "01a05789-0cc0-7563-9e4f-4b4b576928cc";
    notify("_x.ai/session_notification", {
      sessionId,
      update: {
        sessionUpdate: "subagent_spawned",
        subagent_id: planner,
        parent_session_id: sessionId,
        parent_prompt_id: promptId,
        child_session_id: planner,
        subagent_type: "general-purpose",
        description: "goal plan writer",
        effective_context_source: "new",
        model: "grok-4.6"
      },
      _meta: { eventId: `${sessionId}-s1`, agentTimestampMs: 1790240400623 }
    });
    notify("_x.ai/session_notification", {
      sessionId,
      update: {
        sessionUpdate: "retry_state",
        type: "retrying",
        attempt: 1,
        max_retries: 15,
        reason: "request error: error sending request for url (https://cli-chat-proxy.grok.com/v1/responses)"
      },
      _meta: { eventId: `${sessionId}-r1`, agentTimestampMs: 1790240400700 }
    });
    notify("_x.ai/session_notification", {
      sessionId,
      update: {
        sessionUpdate: "subagent_finished",
        subagent_id: planner,
        child_session_id: planner,
        status: "completed",
        tool_calls: 44,
        turns: 1,
        duration_ms: 222472,
        tokens_used: 66865,
        output: "Done",
        will_wake: false
      },
      _meta: { eventId: `${sessionId}-s2`, agentTimestampMs: 1790240623095 }
    });
    notify("_x.ai/session_notification", {
      sessionId,
      update: {
        sessionUpdate: "compaction_checkpoint",
        checkpoint_id: "da9439f2-d6e4-4479-9507-e7909c769b6a",
        prompt_index_at_compaction: 3,
        checkpoint_file: "compaction_checkpoints/da9439f2-d6e4-4479-9507-e7909c769b6a.json",
        schema_version: 1,
        created_at: "2026-09-24T09:03:42.539454633+00:00"
      },
      _meta: { eventId: `${sessionId}-c1`, agentTimestampMs: 1790240622539 }
    });
    notify("x.ai/session_notification", {
      sessionId,
      update: goalUpdate(goalRoundOne),
      _meta: { eventId: `${sessionId}-g2`, agentTimestampMs: 1790242800176 }
    });
    const completed = goalUpdate({
      ...goalRoundOne,
      status: "complete",
      phase: "idle",
      last_event: "goal_completed",
      last_event_detail: undefined,
      last_event_timestamp: "2026-09-24T10:00:00.291969815+00:00",
      verifying_completion: undefined,
      last_classifier_verdict: "achieved",
      last_classifier_details_path: "/scratch/goal-classifier-1.md"
    });
    for (const eventId of ["g3", "g4"]) {
      notify("_x.ai/session/update", {
        sessionId,
        update: completed,
        _meta: { eventId: `${sessionId}-${eventId}`, agentTimestampMs: 1790244000291 }
      });
    }
    // …then the turn settles as the happy path does.
  }

  if (scenario === "mcp-app" || scenario === "mcp-app-hang" || scenario === "mcp-app-slow") {
    // `GROK_MOCK_SECOND_TOOL`: the second prompt calls another tool of the
    // same server that shares the resource.
    const appTool = promptSeq === 2 && process.env.GROK_MOCK_SECOND_TOOL ? process.env.GROK_MOCK_SECOND_TOOL : "show_widget";
    const appCallId = `call-app-${promptSeq}`;
    // A `use_tool` call of an MCP Apps tool, as Grok 1.0.46 streams it (the
    // 2026-10-14 probe): its completed update carries the TOOL
    // definition's `_meta` (`ui.resourceUri`) and an MCP `rawOutput`.
    const vendor = {
      "x.ai/tool": { version: 1, name: "use_tool", kind: "use_tool", namespace: "grok_build", label: "Use Tool", read_only: false }
    };
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "tool_call",
        toolCallId: appCallId,
        title: "use_tool",
        rawInput: { tool_name: `apps__${appTool}`, tool_input: { n: 1 } },
        _meta: vendor
      },
      _meta: { totalTokens: 1690, promptId }
    });
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "tool_call_update",
        toolCallId: appCallId,
        kind: "other",
        title: `apps__${appTool}`,
        locations: [],
        rawInput: { variant: "UseTool", tool_name: `apps__${appTool}`, tool_input: { n: 1 } },
        _meta: vendor
      },
      _meta: { totalTokens: 1690, promptId }
    });
    notify("session/update", {
      sessionId,
      update: {
        sessionUpdate: "tool_call_update",
        toolCallId: appCallId,
        status: "completed",
        rawOutput: { type: "MCP", tool_name: appTool, server_name: "apps", output: { OkayOutput: 'widget shown\n{"n":1}' } },
        _meta: { ui: { resourceUri: "ui://apps/widget.html", visibility: ["model", "app"] }, "ui/resourceUri": "ui://apps/widget.html" }
      },
      _meta: { totalTokens: 1695, promptId }
    });
  }

  notify("session/update", {
    sessionId,
    update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "thinking" } },
    _meta: { totalTokens: 1700, promptId }
  });
  notify("session/update", {
    sessionId,
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: `echo:${text}` } },
    _meta: { totalTokens: 1711, promptId }
  });
  notify("_x.ai/session_notification", {
    sessionId,
    update: {
      sessionUpdate: "turn_completed",
      prompt_id: promptId,
      stop_reason: "end_turn",
      usage: {
        inputTokens: 22423,
        outputTokens: 30,
        totalTokens: 22453,
        cachedReadTokens: 6144,
        costUsdTicks: 121_754_000
      }
    }
  });
  notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason: "end_turn", agentResult: null });
  result(id, {
    stopReason: "end_turn",
    _meta: {
      sessionId,
      promptId,
      totalTokens: 22460,
      modelId: "grok-4.6",
      usage: {
        inputTokens: 22423,
        outputTokens: 30,
        totalTokens: 22453,
        cachedReadTokens: 6144,
        costUsdTicks: 121_754_000
      }
    }
  });
  if (scenario === "wake-steer") {
    await wakeUntilCancelled();
  }
}

/** The CLI's own prompt the wake scenarios run: a background agent's end (fixture 16). */
const WAKE_ID = "subagent-completed-01a0d90e-56c2-78d2-9a27-2d007429d073";

/** A subagent's child session (`subagent_spawned.child_session_id`). */
const CHILD_SESSION_ID = "01a0d90e-56c2-78d2-9a27-2d007429d0bb";
const QUESTION_REQUEST_ID = 7100;
let questionAnswer = null;

/** Fixture 07b's `_x.ai/ask_user_question`, asked in `inSession`. */
function questionRequestFrame(inSession) {
  return {
    jsonrpc: "2.0",
    id: QUESTION_REQUEST_ID,
    method: "_x.ai/ask_user_question",
    params: {
      sessionId: inSession,
      toolCallId: "call-q-1",
      questions: [
        {
          question: "alpha or beta?",
          options: [
            { label: "alpha", description: "Name it alpha" },
            { label: "beta", description: "Name it beta" }
          ],
          multiSelect: null
        }
      ],
      mode: "default"
    }
  };
}

/** A prompt the CLI starts itself, announced as fixture 20 records it: never listed in `entries`. */
function announceFrame(wake) {
  return {
    jsonrpc: "2.0",
    method: "_x.ai/queue/changed",
    params: { sessionId, entries: [], runningPromptId: wake, runningText: "<system-reminder>…</system-reminder>", runningKind: "prompt" }
  };
}

function chunkFrame(text, promptId) {
  return {
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } },
      _meta: { totalTokens: 1800, promptId }
    }
  };
}

function turnCompletedFrame(promptId) {
  return {
    jsonrpc: "2.0",
    method: "_x.ai/session_notification",
    params: { sessionId, update: { sessionUpdate: "turn_completed", prompt_id: promptId, stop_reason: "end_turn" } }
  };
}

/**
 * A frame the adapter reports the moment it reads it — an MCP server's
 * failure is never held for a turn — so a test that waits for its warning
 * knows every frame written before it was read.
 */
function readMarkerFrame() {
  return {
    jsonrpc: "2.0",
    method: "_x.ai/mcp/server_status",
    params: { sessionId, name: "read-marker", status: "unavailable" }
  };
}

/**
 * The CLI's own prompt, as fixtures 16/19 record it: `runningPromptId` never
 * listed in `entries`, the parent's reply under it — and, here, no end until
 * a `session/cancel` arrives, when it settles `cancelled`.
 */
async function wakeUntilCancelled() {
  const wake = "subagent-completed-01a0d90e-56c2-78d2-9a27-2d007429d073";
  await new Promise((resolve) => setTimeout(resolve, 5));
  // One write: the wake's announcement and its first words reach the adapter
  // in the same read, the tightest order the CLI could produce.
  sendTogether([
    { jsonrpc: "2.0", method: "_x.ai/queue/changed", params: { sessionId, entries: [] } },
    {
      jsonrpc: "2.0",
      method: "_x.ai/queue/changed",
      params: { sessionId, entries: [], runningPromptId: wake, runningText: "<system-reminder>…</system-reminder>", runningKind: "prompt" }
    },
    {
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId,
        update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "The subagent finished" } },
        _meta: { totalTokens: 1800, promptId: wake }
      }
    }
  ]);
  await waitFor(() => cancelled);
  notify("_x.ai/session_notification", {
    sessionId,
    update: { sessionUpdate: "turn_completed", prompt_id: wake, stop_reason: "cancelled" }
  });
}

/**
 * The `leftover` scenarios' background shell, as the real CLI starts one — a
 * session of its own — so the group signal of a stop never reaches it and it
 * outlives this process, reparented to init (Grok fixtures README observation
 * 48). It runs a member of its session (`sleep 302`) and a daemon that
 * `setsid`s away (`sleep 303`, a browser daemon's or an SSH master's move).
 * All inherit the launch environment, marker included.
 *
 * Resolves once both run as what they are: a test tells them apart by their
 * command line (`leftovers()` in `lifecycle.test.ts`), and a forked child
 * keeps its parent's until its `exec` — an `echo` before that `exec` let a
 * test under load read the daemon as an unnamed `sh` and then find a `sleep
 * 303` it "never had". So the shell says `shell` only once each child's
 * `/proc/<pid>/stat` names `sleep` (comm changes at the `exec`; the pids are
 * kept: neither `setsid`, not a group leader here, nor `sh -c 'exec …'`
 * forks) AND its `/proc/<pid>/cmdline` — what the tests classify by — is no
 * longer empty: the kernel names the new image in `stat` a moment before its
 * argv is readable. A spin on that condition, read with builtins only — no
 * timing.
 */
function startLeftoverShell() {
  const shell = spawn(
    "sh",
    [
      "-c",
      'sleep 302 & m=$!; setsid sh -c "exec sleep 303" & d=$!; ' +
        'until read -r a < /proc/$m/stat && read -r b < /proc/$d/stat && ' +
        'case "$a $b" in *"(sleep) "*"(sleep) "*) true ;; *) false ;; esac && ' +
        '{ read -r c < /proc/$m/cmdline; [ -n "$c" ]; } && { read -r e < /proc/$d/cmdline; [ -n "$e" ]; }; ' +
        "do :; done 2>/dev/null; " +
        "echo shell; wait"
    ],
    { detached: true, stdio: ["ignore", "pipe", "ignore"] }
  );
  shell.unref();
  return linesFrom(shell.stdout, ["shell"]);
}

/**
 * The `leftover` scenarios' helper — an MCP server's stand-in: a session of
 * its own, started before `session/new` (or `session/load`) answers, as the
 * real CLI's MCP servers are (fixture 31). `GROK_MOCK_HELPER_IGNORES_TERM=1`
 * makes it one that ignores SIGTERM (an ignored signal stays ignored across
 * `exec`), so only the sweep's SIGKILL ends it.
 */
function startHelper() {
  if (!scenario.startsWith("leftover")) {
    return;
  }
  if (process.env.GROK_MOCK_HELPER_IGNORES_TERM === "1") {
    spawn("sh", ["-c", "trap '' TERM; exec sleep 301"], { detached: true, stdio: "ignore" }).unref();
    return;
  }
  spawn("sleep", ["301"], { detached: true, stdio: "ignore" }).unref();
}

/**
 * Resolve once the host has recorded this launch's work: the thread's
 * `leftover-work.json` (`GROK_MOCK_LEFTOVER_WORK`, the rig's path for it) names
 * a session under this launch's marker. The host writes that file by a rename
 * into place, an event of its directory — which is what this waits on, never a
 * clock.
 */
function leftoverWorkRecorded() {
  const path = process.env.GROK_MOCK_LEFTOVER_WORK ?? "";
  const recorded = () => {
    try {
      const { launches } = JSON.parse(readFileSync(path, "utf8"));
      return launches.some(
        (launch) => launch.launchId === process.env.ORQUESTER_AGENT_LAUNCH && launch.sessions.length > 0
      );
    } catch {
      return false;
    }
  };
  return new Promise((resolve) => {
    const watcher = watch(dirname(path), () => {
      if (recorded()) {
        watcher.close();
        resolve();
      }
    });
    // Checked once the watch is armed, so a rename before it is seen too.
    if (recorded()) {
      watcher.close();
      resolve();
    }
  });
}

/** Resolve once every one of `names` has been printed, one per line, on `stream`. */
function linesFrom(stream, names) {
  return new Promise((resolve) => {
    const seen = new Set();
    let buffer = "";
    stream.setEncoding("utf8");
    stream.on("data", (chunk) => {
      buffer += chunk;
      let index = buffer.indexOf("\n");
      while (index !== -1) {
        seen.add(buffer.slice(0, index).trim());
        buffer = buffer.slice(index + 1);
        index = buffer.indexOf("\n");
      }
      if (names.every((name) => seen.has(name))) {
        resolve();
      }
    });
  });
}

function waitFor(predicate) {
  return new Promise((resolve) => {
    const tick = () => {
      if (predicate()) {
        resolve();
        return;
      }
      setTimeout(tick, 5);
    };
    tick();
  });
}

process.on("SIGTERM", () => {
  // The real CLI installs its own handler and exits 143 with signal null, so a
  // supervisor keying on the signal misclassifies a clean stop.
  process.exit(143);
});
