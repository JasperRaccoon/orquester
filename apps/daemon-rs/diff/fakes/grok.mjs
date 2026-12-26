// A fake Grok: `grok … agent stdio`, ACP over NDJSON, shaped on test/fixtures/grok (and on the
// daemon's own mock, adapters/grok/testing/mock-grok.mjs). Sessions are kept in $GROK_HOME/fake-sessions.
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fixture, gate, onLines, parsePrompt, recorder, rewriter, send, splitFirst } from "./lib.mjs";

const VERSION = "1.0.50";
const argv = process.argv.slice(2);
if (argv.includes("--version") || argv.includes("-v")) { console.log(`grok ${VERSION}`); process.exit(0); }
const log = recorder("grok");
const HOME = process.env.GROK_HOME ?? join(homedir(), ".grok");
if (argv[0] === "models") {
  console.log("You are logged in with grok.com.\n\nDefault model: grok-4.6\n\nAvailable models:\n  * grok-4.6 (default)\n  - grok-4.5");
  process.exit(0);
}
if (argv[0] === "inspect") {
  console.log(JSON.stringify({ version: VERSION, cwd: process.cwd(), skills: [], plugins: [], hooks: [], mcpServers: [], rules: [] }));
  process.exit(0);
}
if (!(argv.includes("agent") && argv.includes("stdio"))) {
  process.stdout.write("fake grok ready\r\n");
  process.stdin.on("data", () => undefined);
  process.stdin.on("end", () => process.exit(0));
} else serve();

function serve() {
  const STORE = join(HOME, "fake-sessions");
  let session = null;
  let events = 0;
  const option = (name) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
  const free = argv.includes("--always-approve") || ["bypassPermissions", "dontAsk"].includes(option("--permission-mode"));
  const result = (requestId, value) => send({ jsonrpc: "2.0", id: requestId, result: value });
  const fail = (requestId, code, message) => send({ jsonrpc: "2.0", id: requestId, error: { code, message } });
  const notify = (method, params) => send({ jsonrpc: "2.0", method, params });
  let asked = 0;
  const waiting = new Map();
  const ask = (method, params) => new Promise((done) => { const requestId = asked++; waiting.set(requestId, done); send({ jsonrpc: "2.0", id: requestId, method, params }); });
  const models = {
    currentModelId: "grok-4.6",
    availableModels: [
      { modelId: "grok-4.6", name: "Grok 4.6", _meta: { totalContextTokens: 500_000, supportsReasoningEffort: true, reasoningEffort: "high", reasoningEfforts: [{ id: "high", value: "high", label: "High Effort", default: true }, { id: "low", value: "low", label: "Low Effort", default: false }] } },
      { modelId: "grok-4.5", name: "Grok 4.5", _meta: { totalContextTokens: 500_000 } }
    ]
  };
  const commands = [{ name: "compact", description: "Compress conversation history", input: { hint: "optional" } }, { name: "always-approve", description: "Toggle always-approve mode", input: { hint: "on|off" } }, { name: "context", description: "Show context window usage", input: null }];
  const save = () => { mkdirSync(STORE, { recursive: true }); writeFileSync(join(STORE, `${session.id}.json`), JSON.stringify(session)); };
  const update = (fields, promptId, meta = {}) => {
    const params = { sessionId: session.id, update: fields, _meta: { totalTokens: 1_724 + events, eventId: `${session.id}-${++events}`, agentTimestampMs: Date.now(), ...(promptId ? { promptId } : {}), ...meta } };
    if (promptId && !meta.isReplay) session.updates.push(fields);
    notify("session/update", params);
  };
  let turn = null;
  /** Kinds of tool the person allowed for the session. */
  const remembered = new Set();

  /** The daemon's own MCP server, as this chat's agent reaches it. */
  let server = null;
  const mcp = async (method, params) => {
    const headers = Object.fromEntries((server.headers ?? []).map(({ name, value }) => [name, value]));
    const answer = await fetch(server.url, { method: "POST", headers: { "content-type": "application/json", accept: "application/json, text/event-stream", ...headers }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }) });
    const text = await answer.text();
    return JSON.parse(text.startsWith("{") ? text : text.split("\n").find((line) => line.startsWith("data: ")).slice(6));
  };

  const APP_TOOLS = [
    { name: "show", description: "Shows the board", _meta: { ui: { resourceUri: "ui://board/page" } }, enabled: true },
    { name: "move", title: "Move a card", description: "Moves a card", inputSchema: { type: "object" }, annotations: { readOnlyHint: true }, _meta: { ui: { visibility: ["app"] } }, enabled: true },
    { name: "secret", description: "Only for the model", _meta: { ui: { visibility: ["model"] } }, enabled: true },
    { name: "break", description: "Fails", enabled: true }, { name: "off", description: "Switched off", enabled: false }
  ];

  const calls = {
    initialize: () => ({
      protocolVersion: 1,
      agentCapabilities: { loadSession: true, promptCapabilities: { image: false, audio: false, embeddedContext: true }, mcpCapabilities: { http: true, sse: true }, sessionCapabilities: { list: {}, resume: {}, close: {} } },
      authMethods: [{ id: "cached_token", name: "cached_token", description: "Cached token" }, { id: "grok.com", name: "Grok", description: "Sign in with Grok" }],
      _meta: { defaultAuthMethodId: "cached_token", agentVersion: VERSION, currentWorkingDirectory: process.cwd(), modelState: models, availableCommands: commands }
    }),
    authenticate: () => ({ _meta: { auth_mode: "Oidc" } }),
    "session/new": (params) => {
      server = params.mcpServers?.find((item) => item.url) ?? null;
      session = { id: randomUUID(), cwd: params.cwd, updates: [], turns: [] };
      save();
      setImmediate(() => update({ sessionUpdate: "available_commands_update", availableCommands: commands }));
      return { sessionId: session.id, models };
    },
    "session/load": (params) => {
      const file = join(STORE, `${params.sessionId}.json`);
      if (!existsSync(file)) throw { code: -32603, message: "Path not found." };
      session = JSON.parse(readFileSync(file, "utf8"));
      server = params.mcpServers?.find((item) => item.url) ?? null;
      for (const fields of [...session.updates]) notify("session/update", { sessionId: session.id, update: fields, _meta: { eventId: `${session.id}-${++events}`, agentTimestampMs: Date.now(), isReplay: true } });
      return { models };
    },
    "session/set_model": (params) => ({ _meta: { model: { Ok: params.modelId } } }),
    "session/set_mode": () => ({}),
    "session/close": () => ({}),
    // One MCP server with an app: a tool that shows a page, one only the page may call, one it may not.
    "_x.ai/mcp/list": () => ({ result: { servers: [{ name: "board", session: { status: "connected", tools: APP_TOOLS } }], sessionMcpResolved: true } }),
    "_x.ai/mcp/call": ({ tool, arguments: args }) => ({ result: tool === "break" ? { content: [{ type: "text", text: "It broke" }], isError: true } : { content: [{ type: "text", text: `${tool} got ${JSON.stringify(args)}` }] } }),
    "_x.ai/mcp/read_resource": ({ uri }) => {
      if (uri !== "ui://board/page") throw { code: -32002, message: `Resource not found: ${uri}` };
      return { result: { contents: [{ uri, mimeType: "text/html;profile=mcp-app", text: "<!doctype html><p>A board</p>", _meta: { ui: { prefersBorder: true } } }] } };
    }
  };

  onLines(process.stdin, (frame) => {
    if (frame.method === undefined) {
      log({ answer: frame.result ?? frame.error });
      waiting.get(frame.id)?.(frame.result ?? {});
      waiting.delete(frame.id);
      return;
    }
    log({ call: frame.method, params: frame.params });
    if (frame.method === "session/cancel") { turn?.cancel(); return; }
    if (frame.method === "session/prompt") { void prompt(frame.id, frame.params); return; }
    if (frame.id === undefined) return;
    if (!calls[frame.method]) return fail(frame.id, -32601, "Method not found");
    try { result(frame.id, calls[frame.method](frame.params ?? {})); } catch (error) { if (error instanceof Error) throw error; fail(frame.id, error.code, error.message); }
  }, () => process.exit(0));

  const TOOL = { bash: ["run_terminal_command", "execute", "Run Command", false], write: ["write", "write", "Write", false], ask_user_question: ["ask_user_question", "ask_user", "Ask User", true], todo_write: ["todo_write", "todo", "Todo", false] };
  const toolMeta = (name) => ({ "x.ai/tool": { version: 1, name: TOOL[name][0], kind: TOOL[name][1], namespace: "grok_build", label: TOOL[name][2], read_only: TOOL[name][3] } });

  async function prompt(requestId, params) {
    let cancel;
    const cancelled = new Promise((done) => { cancel = done; });
    turn = { interrupted: false, cancelled, cancel: () => { turn.interrupted = true; cancel(); } };
    const promptId = randomUUID();
    const text = params.prompt.map((block) => block.text ?? "").join("\n");
    notify("_x.ai/queue/changed", { sessionId: session.id, entries: [{ id: promptId, version: 0, kind: "prompt", text, position: 0 }] });
    update({ sessionUpdate: "user_message_chunk", content: { type: "text", text } }, promptId);
    const chunk = (kind) => (words) => {
      const middle = Math.ceil(words.length / 2);
      for (const part of [words.slice(0, middle), words.slice(middle)].filter(Boolean)) update({ sessionUpdate: kind, content: { type: "text", text: part } }, promptId);
    };
    const say = chunk("agent_message_chunk");
    const permission = async (toolCall, options) => {
      if (free || remembered.has(toolCall.kind)) return "allow-once";
      notify("_x.ai/session_notification", { sessionId: session.id, update: { sessionUpdate: "pending_interaction", tool_call_id: toolCall.toolCallId, kind: "permission" } });
      const answer = await Promise.race([ask("session/request_permission", { sessionId: session.id, toolCall, options }), cancelled.then(() => ({ outcome: { outcome: "cancelled" } }))]);
      notify("_x.ai/session_notification", { sessionId: session.id, update: { sessionUpdate: "interaction_resolved", tool_call_id: toolCall.toolCallId } });
      if (/^allow-(always|edits)/.test(answer.outcome?.optionId ?? "")) remembered.add(toolCall.kind);
      return answer.outcome?.outcome === "selected" ? answer.outcome.optionId : null;
    };
    const verbs = {
      say,
      think: chunk("agent_thought_chunk"),
      bash: async (command) => {
        const toolCallId = `call-${randomUUID()}-0`;
        update({ sessionUpdate: "tool_call", toolCallId, title: "run_terminal_command", rawInput: { command, description: `Run ${command}` }, _meta: toolMeta("bash") }, promptId);
        const rawInput = { variant: "Bash", command, description: `Run ${command}` };
        update({ sessionUpdate: "tool_call_update", toolCallId, kind: "execute", title: `Execute \`${command}\``, rawInput, _meta: toolMeta("bash") }, promptId);
        const choice = await permission({ toolCallId, kind: "execute", title: `Execute \`${command}\``, rawInput, _meta: toolMeta("bash") }, [{ optionId: "allow-always", name: "Yes, and don't ask again", kind: "allow_always" }, { optionId: "allow-once", name: "Yes", kind: "allow_once" }, { optionId: "reject-once", name: "No, and tell Grok what to do differently", kind: "reject_once" }]);
        if (!choice || choice.startsWith("reject")) {
          update({ sessionUpdate: "tool_call_update", toolCallId, status: "failed", content: [{ type: "content", content: { type: "text", text: "The user rejected this tool call." } }] }, promptId);
          if (!turn.interrupted) say("I was not allowed to run it.");
          return;
        }
        let output = "";
        let exit_code = 0;
        try { output = execFileSync("/bin/sh", ["-c", command], { cwd: session.cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }); } catch (error) { output = `${error.stdout ?? ""}${error.stderr ?? ""}`; exit_code = error.status ?? 1; }
        update({ sessionUpdate: "tool_call_update", toolCallId, status: "completed", content: [{ type: "content", content: { type: "text", text: output } }], rawOutput: { type: "Bash", output_for_prompt: output, exit_code, command, truncated: false, timed_out: false, current_dir: session.cwd } }, promptId);
      },
      write: async (rest) => {
        const [file, words] = splitFirst(rest);
        const file_path = resolve(session.cwd, file);
        const content = `${words}\n`;
        const toolCallId = `call-${randomUUID()}-0`;
        const oldText = existsSync(file_path) ? readFileSync(file_path, "utf8") : "";
        update({ sessionUpdate: "tool_call", toolCallId, title: "write", rawInput: { file_path, content }, _meta: toolMeta("write") }, promptId);
        const call = { toolCallId, kind: "edit", title: `Write \`${file_path}\``, rawInput: { variant: "Write", file_path, content }, _meta: toolMeta("write") };
        update({ sessionUpdate: "tool_call_update", ...call, content: [{ type: "diff", path: file_path, oldText, newText: content }], locations: [{ path: file_path }] }, promptId);
        const choice = await permission(call, [{ optionId: "allow-edits-session", name: "Yes, allow all edits during this session", kind: "allow_always" }, { optionId: "allow-once", name: "Yes", kind: "allow_once" }, { optionId: "reject-once", name: "No, and tell Grok what to do differently", kind: "reject_once" }]);
        if (!choice || choice.startsWith("reject")) { update({ sessionUpdate: "tool_call_update", toolCallId, status: "failed", content: [{ type: "content", content: { type: "text", text: "The user rejected this tool call." } }] }, promptId); return; }
        mkdirSync(join(file_path, ".."), { recursive: true });
        writeFileSync(file_path, content);
        const said = `The file ${file_path} has been ${oldText ? "updated" : "created"}.`;
        update({ sessionUpdate: "tool_call_update", toolCallId, status: "completed", content: [{ type: "diff", path: file_path, oldText, newText: content }], rawOutput: { type: "SearchReplace", EditsApplied: { old_string: oldText, new_string: content, tool_output_for_prompt: said, tool_output_for_prompt_concise: said, absolute_path: file_path } } }, promptId);
      },
      ask: async () => {
        const toolCallId = `call-${randomUUID()}-0`;
        const questions = [{ question: "Which colour?", options: [{ label: "Red", description: "Warm" }, { label: "Blue", description: "Cold" }], multiSelect: null }];
        update({ sessionUpdate: "tool_call", toolCallId, title: "ask_user_question", rawInput: { questions }, _meta: toolMeta("ask_user_question") }, promptId);
        const answer = await Promise.race([ask("_x.ai/ask_user_question", { sessionId: session.id, toolCallId, questions, mode: "default" }), cancelled.then(() => ({}))]);
        update({ sessionUpdate: "tool_call_update", toolCallId, status: "completed", content: [{ type: "content", content: { type: "text", text: JSON.stringify(answer) } }] }, promptId);
        if (!turn.interrupted) say(`Answered ${JSON.stringify(answer)}`);
      },
      plan: chunk("agent_thought_chunk"), // Its plan mode ends in a request of its own (capture 07).
      todo: () => update({ sessionUpdate: "plan", entries: [{ content: "First", status: "completed", priority: "medium" }, { content: "Second", status: "in_progress", priority: "medium" }] }, promptId),
      tool: async (rest) => {
        const [name, text] = splitFirst(rest);
        const answer = name === "list" ? await mcp("tools/list", {}) : await mcp("tools/call", { name, arguments: JSON.parse(text || "{}") });
        log({ tool: name, answer });
      },
      app: (text) => {
        const toolCallId = `call-${randomUUID()}-0`;
        const rawInput = { tool_name: "board__show", arguments: { text } };
        update({ sessionUpdate: "tool_call", toolCallId, title: "use_tool", rawInput }, promptId);
        update({ sessionUpdate: "tool_call_update", toolCallId, status: "completed", title: "use_tool", content: [{ type: "content", content: { type: "text", text } }], rawOutput: { type: "MCP", server_name: "board", tool_name: "show", output: { OkayOutput: text } }, _meta: { ui: { resourceUri: "ui://board/page" } } }, promptId);
      },
      gate: (name) => gate(name, cancelled),
      wait: async () => { say("Working on it"); await cancelled; },
      die: () => { process.stderr.write("fatal: the fake was told to die\n"); process.exit(7); },
      replay: async (number) => {
        const lines = fixture("grok", number).filter((line) => line.frame && typeof line.frame === "object");
        const first = lines.findIndex((line) => line.dir === "send" && line.frame.method === "session/prompt");
        const recorded = lines.slice(first).find((line) => line.frame.params?.update?.prompt_id ?? line.frame.params?._meta?.promptId);
        const rewrite = rewriter({ [lines[first].frame.params.sessionId]: session.id, [recorded?.frame.params._meta?.promptId ?? recorded?.frame.params.update.prompt_id]: promptId, "~/tmp/agent-chat-fixtures/grok/sandbox": session.cwd });
        let streaming = false;
        for (const { dir, frame } of lines.slice(first + 1)) {
          if (dir !== "recv" || !frame.method || /queue|sessions\/changed|mcp/.test(frame.method)) continue;
          if (frame.method === "_x.ai/session/prompt_complete" || frame.params?.update?.sessionUpdate === "turn_completed") break;
          // The adapter writes streamed text on a timer: after the last piece it gets the time to.
          const chunk = /_chunk$/.test(frame.params?.update?.sessionUpdate ?? "");
          if (streaming && !chunk) await new Promise((next) => setTimeout(next, 400));
          streaming = chunk;
          if (frame.id !== undefined) await ask(frame.method, rewrite(frame.params));
          else send(rewrite(frame));
          await new Promise((next) => setImmediate(next));
        }
      }
    };
    let stopReason = "end_turn";
    if (text.trimEnd().split("\n").at(-1).startsWith("/compact")) {
      notify("_x.ai/session_notification", { sessionId: session.id, update: { sessionUpdate: "auto_compact_completed", tokens_before: 22_540, tokens_after: 900 } });
      say("Compacted.");
    } else for (const [verb, rest] of parsePrompt(text)) {
      if (turn.interrupted) break;
      if (verb === "limit") { stopReason = "rate_limit"; break; }
      if (verb === "fail") { save(); turn = null; return fail(requestId, -32603, "the fake was told to fail"); }
      await (verbs[verb] ?? (() => say(`I do not know how to ${verb}`)))(rest);
    }
    if (turn.interrupted) stopReason = "cancelled";
    const usage = { inputTokens: 45_406, outputTokens: 139, totalTokens: 45_545, cachedReadTokens: 22_400, cacheCreationTokens: 0, reasoningTokens: 75, modelCalls: 1, apiDurationMs: 10, costUsdTicks: 197_356_400 };
    notify("_x.ai/session_notification", { sessionId: session.id, update: { sessionUpdate: "turn_completed", prompt_id: promptId, stop_reason: stopReason, usage: { ...usage, modelUsage: { "grok-4.6-build": usage }, numTurns: 1 }, elapsed_ms: 50 }, _meta: { eventId: `${session.id}-${++events}`, agentTimestampMs: Date.now() } });
    notify("_x.ai/session/prompt_complete", { sessionId: session.id, promptId, stopReason, agentResult: null });
    session.turns.push(promptId);
    save();
    turn = null;
    result(requestId, { stopReason, _meta: { sessionId: session.id, requestId: promptId, promptId } });
  }
}
