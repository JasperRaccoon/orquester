// A fake Claude Code: the CLI's side of the `--input-format stream-json` protocol the Agent SDK
// speaks, with the messages shaped on (or replayed from) test/fixtures/claude.
import { execFileSync } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fixture, gate, id, onLines, parsePrompt, recorder, rewriter, send, splitFirst } from "./lib.mjs";

const VERSION = "2.1.300";
const argv = process.argv.slice(2);
if (argv.includes("--version") || argv.includes("-v")) { console.log(`${VERSION} (Claude Code)`); process.exit(0); }

const log = recorder("claude");
const option = (name) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);

if (!argv.includes("--input-format")) {
  if (argv[0] === "plugin") { console.log(argv.includes("--json") ? "[]" : "No plugins installed."); process.exit(0); }
  if (argv[0] === "auth" && argv[1] === "status") { console.log(JSON.stringify({ loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty", email: "user@example.invalid", subscriptionType: "max" })); process.exit(0); }
  // A terminal session: the TUI is one line and an echo.
  process.stdout.write("fake claude ready\r\n");
  process.stdin.on("data", () => undefined);
  process.stdin.on("end", () => process.exit(0));
} else {
  headless();
}

function headless() {
  const resumed = option("--resume");
  const session = option("--session-id") ?? (resumed && !argv.includes("--fork-session") ? resumed : randomUUID());
  let mode = option("--permission-mode") ?? "default";
  let model = option("--model") ?? "claude-sonnet-5";
  const cwd = process.cwd();
  const transcript = join(process.env.CLAUDE_CONFIG_DIR ?? join(homedir(), ".claude"), "projects", cwd.replace(/[^a-zA-Z0-9]/g, "-"), `${session}.jsonl`);
  let parent = null;
  if (existsSync(transcript)) {
    const cutAt = option("--resume-session-at");
    const rows = readFileSync(transcript, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    parent = cutAt ?? rows.filter((row) => row.uuid).at(-1)?.uuid ?? null;
  }
  const persist = (type, message, uuid) => {
    mkdirSync(join(transcript, ".."), { recursive: true });
    appendFileSync(transcript, `${JSON.stringify({ parentUuid: parent, isSidechain: false, userType: "external", cwd, sessionId: session, version: VERSION, type, message, uuid, timestamp: new Date().toISOString() })}\n`);
    parent = uuid;
  };

  const waiting = new Map();
  const ask = (request) => new Promise((done) => {
    const request_id = randomUUID();
    waiting.set(request_id, done);
    send({ type: "control_request", request_id, request });
  });
  const queue = [];
  /** Commands that go on until somebody stops them, by task id. */
  const jobs = new Map();
  let turn = null; // { interrupted, cancel }
  const recorded = (op) => fixture("claude", "13").find((line) => line.kind === "control" && line.data.op.startsWith(op) && line.data.result)?.data.result;

  const answers = {
    initialize: () => {
      const result = fixture("claude", "01").find((line) => line.data.op === "initializationResult").data.result;
      return { ...result, commands: result.commands.slice(0, 6), pid: process.pid };
    },
    interrupt: () => { turn?.cancel(); return { still_queued: [] }; },
    set_permission_mode: (request) => { mode = request.mode; return { mode }; },
    set_model: (request) => { model = request.model ?? model; return {}; },
    get_usage: () => recorded("usage_EXPERIMENTAL"),
    get_context_usage: () => recorded("getContextUsage"),
    mcp_status: () => ({ mcpServers: [] }),
    background_tasks: () => { for (const job of jobs.values()) job.toBackground(); return {}; },
    stop_task: ({ task_id }) => { jobs.get(task_id)?.stop(); return {}; }
  };

  onLines(process.stdin, (frame) => {
    if (frame.type === "control_response") {
      log({ answer: frame.response.response ?? frame.response });
      waiting.get(frame.response.request_id)?.(frame.response.response ?? { behavior: "deny", message: frame.response.error });
      waiting.delete(frame.response.request_id);
      return;
    }
    if (frame.type === "control_request") {
      log({ control: frame.request });
      const answer = answers[frame.request.subtype];
      const response = answer ? { subtype: "success", request_id: frame.request_id, response: answer(frame.request) } : { subtype: "success", request_id: frame.request_id, response: {} };
      send({ type: "control_response", response });
      return;
    }
    log({ input: frame });
    if (frame.type === "user") { queue.push(frame); void pump(); }
  }, () => process.exit(0));

  const base = () => ({ session_id: session, uuid: randomUUID() });
  const usage = (output) => ({ input_tokens: 2, cache_creation_input_tokens: 100, cache_read_input_tokens: 25_000, cache_creation: { ephemeral_5m_input_tokens: 0, ephemeral_1h_input_tokens: 100 }, output_tokens: output, service_tier: "standard" });
  let calls = 0;

  const stream = (event) => send({ type: "stream_event", event, parent_tool_use_id: null, ...base() });
  /** One model message of one content block, streamed and then whole, as the CLI prints them. */
  function message(block, deltas, stopReason) {
    calls += 1;
    const shell = { model, id: id("msg_"), type: "message", role: "assistant", stop_reason: null, stop_sequence: null, usage: usage(2) };
    send({ type: "system", subtype: "status", status: "requesting", ...base() });
    stream({ type: "message_start", message: { ...shell, content: [] } });
    const empty = block.type === "text" ? { type: "text", text: "" } : block.type === "thinking" ? { type: "thinking", thinking: "", signature: "" } : { ...block, input: {} };
    stream({ type: "content_block_start", index: 0, content_block: empty });
    for (const delta of deltas) stream({ type: "content_block_delta", index: 0, delta });
    const whole = { type: "assistant", message: { ...shell, content: [block] }, parent_tool_use_id: null, ...base() };
    send(whole);
    persist("assistant", whole.message, whole.uuid);
    stream({ type: "content_block_stop", index: 0 });
    stream({ type: "message_delta", delta: { stop_reason: stopReason, stop_sequence: null }, usage: usage(20) });
    stream({ type: "message_stop" });
  }
  const say = (text) => {
    const middle = Math.ceil(text.length / 2);
    message({ type: "text", text }, [text.slice(0, middle), text.slice(middle)].filter(Boolean).map((part) => ({ type: "text_delta", text: part })), "end_turn");
    return text;
  };
  const think = (text) => message({ type: "thinking", thinking: text, signature: "c2ln" }, [{ type: "thinking_delta", thinking: text }, { type: "signature_delta", signature: "c2ln" }], "end_turn");

  let lastTool;
  /** Tools the person allowed for the session. */
  const remembered = new Set();

  /** A tool call: asks when the mode wants it, runs, prints its result. Returns false when it was refused. */
  async function tool(name, input, run, { asks = mode !== "bypassPermissions", suggestions } = {}) {
    const block = { type: "tool_use", id: id("toolu_"), name, input };
    lastTool = block.id;
    message(block, [{ type: "input_json_delta", partial_json: JSON.stringify(input) }], "tool_use");
    let answer = { behavior: "allow", updatedInput: input };
    if (asks && !remembered.has(name)) answer = await Promise.race([ask({ subtype: "can_use_tool", tool_name: name, display_name: name, input, tool_use_id: block.id, ...(suggestions ? { permission_suggestions: suggestions } : {}) }), turn.cancelled.then(() => ({ behavior: "deny", message: "[Request interrupted by user for tool use]" }))]);
    if (name === "AskUserQuestion" && Object.keys(answer.updatedInput?.answers ?? {}).length === 0) {
      await turn.cancelled; // An interrupt answers first, then stops the turn, in either order.
      answer = { behavior: "deny", message: "The user did not answer" };
    }
    const allowed = answer.behavior === "allow";
    for (const change of answer.updatedPermissions ?? []) {
      if (change.type === "setMode") mode = change.mode;
      else for (const rule of change.rules ?? []) remembered.add(rule.toolName);
    }
    const { content, structured, error = false } = allowed ? await run(answer.updatedInput ?? input) : { content: answer.message, structured: `Error: ${answer.message}`, error: true };
    const result = { type: "user", message: { role: "user", content: [{ tool_use_id: block.id, type: "tool_result", content, is_error: error }] }, parent_tool_use_id: null, ...base(), timestamp: new Date().toISOString(), tool_use_result: structured };
    send(result);
    persist("user", result.message, result.uuid);
    if (!allowed && answer.interrupt) turn.cancel();
    return allowed;
  }

  const verbs = {
    say,
    think: (text) => { think(text); return ""; },
    bash: async (command) => {
      const ok = await tool("Bash", { command, description: `Run ${command}` }, () => {
        let stdout = "";
        let failed = false;
        try { stdout = execFileSync("/bin/sh", ["-c", command], { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }); } catch (error) { stdout = `${error.stdout ?? ""}${error.stderr ?? ""}`; failed = true; }
        stdout = stdout.trimEnd();
        return { content: stdout, structured: { stdout, stderr: "", interrupted: false, isImage: false, noOutputExpected: false }, error: failed };
      }, { suggestions: [{ type: "addRules", rules: [{ toolName: "Bash", ruleContent: `${command.split(" ")[0]}:*` }], behavior: "allow", destination: "localSettings" }] });
      return ok ? "" : say("I was not allowed to run it.");
    },
    write: async (rest) => {
      const [file, content] = splitFirst(rest);
      const file_path = resolve(cwd, file);
      await tool("Write", { file_path, content: `${content}\n` }, (input) => {
        const before = existsSync(file_path) ? readFileSync(file_path, "utf8") : null;
        mkdirSync(join(file_path, ".."), { recursive: true });
        writeFileSync(file_path, input.content);
        return { content: `File created successfully at: ${file_path}`, structured: { type: before === null ? "create" : "update", filePath: file_path, content: input.content, structuredPatch: [], originalFile: before } };
      }, { asks: !["bypassPermissions", "acceptEdits"].includes(mode), suggestions: [{ type: "setMode", mode: "acceptEdits", destination: "session" }] });
      return "";
    },
    ask: async () => {
      const questions = [{ question: "Which colour?", header: "Colour", options: [{ label: "Red", description: "Warm" }, { label: "Blue", description: "Cold" }], multiSelect: false }];
      let picked = "nothing";
      await tool("AskUserQuestion", { questions }, (input) => {
        picked = JSON.stringify(input.answers ?? {});
        return { content: `Your questions have been answered: ${picked}.`, structured: { questions, answers: input.answers ?? {}, annotations: {} } };
      }, { asks: true });
      return turn.interrupted ? "" : say(`Answered ${picked}`);
    },
    plan: async (text) => {
      await tool("ExitPlanMode", { plan: `# Plan\n\n- ${text}\n`, planFilePath: join(homedir(), ".claude/plans/fake.md") }, () => ({ content: "User has approved your plan.", structured: { plan: text, isAgent: false } }), { asks: true });
      return "";
    },
    job: async (description) => {
      const task_id = id("b").slice(0, 9);
      const task = (subtype, fields) => send({ type: "system", subtype, task_id, ...fields, ...base() });
      await tool("Bash", { command: description, description }, () => new Promise((done) => {
        const tool_use_id = lastTool;
        const output_file = join(homedir(), `${task_id}.output`);
        let background = false;
        const finish = (content) => done({ content, structured: { stdout: "", stderr: "", interrupted: !background, isImage: false, noOutputExpected: false, ...(background ? { backgroundTaskId: task_id } : {}) } });
        task("task_started", { tool_use_id, description, is_backgrounded: false, task_type: "local_bash" });
        jobs.set(task_id, {
          toBackground: () => {
            if (background) return;
            background = true;
            writeFileSync(output_file, "");
            task("task_updated", { patch: { is_backgrounded: true } });
            finish(`Command was manually backgrounded by user with ID: ${task_id}. Output is being written to: ${output_file}`);
          },
          stop: () => {
            jobs.delete(task_id);
            task("task_updated", { patch: { status: "killed", end_time: Date.now() } });
            task("task_notification", { tool_use_id, status: "stopped", output_file, summary: `${description} was stopped` });
            if (!background) finish("The command was stopped");
          }
        });
        turn.cancelled.then(() => { if (!background) finish("Interrupted"); });
      }), { asks: false });
      return "";
    },
    todo: async () => {
      const todos = [{ content: "First", status: "completed", activeForm: "Doing the first" }, { content: "Second", status: "in_progress", activeForm: "Doing the second" }];
      await tool("TodoWrite", { todos }, () => ({ content: "Todos have been modified successfully.", structured: { oldTodos: [], newTodos: todos } }), { asks: false });
      return "";
    },
    gate: async (name) => { await gate(name, turn.cancelled); return ""; },
    wait: async () => { say("Working on it"); await turn.cancelled; return ""; },
    die: () => { process.stderr.write("fatal: the fake was told to die\n"); process.exit(7); },
    replay: (number, input) => replay(number, input)
  };

  function result(fields) {
    send({
      type: "result", subtype: "success", is_error: false, api_error_status: null, duration_ms: 50, duration_api_ms: 40, num_turns: calls, stop_reason: "end_turn", total_cost_usd: 0.01,
      usage: usage(20), modelUsage: { "claude-sonnet-5": { inputTokens: 2, outputTokens: 20, cacheReadInputTokens: 25_000, cacheCreationInputTokens: 100, webSearchRequests: 0, costUSD: 0.01, contextWindow: 1_000_000, maxOutputTokens: 64_000 } },
      permission_denials: [], terminal_reason: "completed", ...base(), ...fields
    });
  }

  /** The recorded capture's messages, its own turn boundaries kept: the next `input` of the capture ends the turn. */
  async function replay(number, input) {
    const lines = fixture("claude", number);
    const first = lines.findIndex((line) => line.kind === "input");
    const recordedSession = lines.map((line) => line.data?.session_id).find(Boolean);
    const rewrite = rewriter({ [recordedSession]: session, "~/tmp/agent-chat-fixtures/claude/sandbox": cwd, [lines[first].data.uuid]: input.uuid });
    for (const line of lines.slice(first + 1)) {
      if (line.kind === "input") break;
      if (line.kind === "sdk-message") { if (!(line.data.type === "system" && line.data.subtype === "init")) send(rewrite(line.data)); }
      else if (line.kind === "canUseTool") await ask({ subtype: "can_use_tool", tool_name: line.data.toolName, input: rewrite(line.data.input), tool_use_id: rewrite(line.data.options?.toolUseID ?? id("toolu_")) });
      if (line.data?.type === "result") return null;
      await new Promise((next) => setImmediate(next));
    }
    return "";
  }

  async function pump() {
    if (turn) return;
    const input = queue.shift();
    if (!input) return;
    let cancel;
    const cancelled = new Promise((done) => { cancel = done; });
    turn = { cancelled, interrupted: false, cancel: () => { turn.interrupted = true; cancel(); } };
    calls = 0;
    const content = input.message.content;
    const text = typeof content === "string" ? content : content.filter((block) => block.type === "text").map((block) => block.text).join("\n");
    const uuid = input.uuid ?? randomUUID();
    if (input.uuid) for (const state of ["queued", "started"]) send({ type: "command_lifecycle", command_uuid: uuid, state, ...base() });
    persist("user", input.message, uuid);
    send({
      type: "system", subtype: "init", cwd, tools: ["Task", "AskUserQuestion", "Bash", "Edit", "ExitPlanMode", "Read", "Write", "TodoWrite"], mcp_servers: [], model, permissionMode: mode,
      slash_commands: ["compact", "context", "review", "goal"], apiKeySource: "none", claude_code_version: VERSION, output_style: "default", agents: ["claude", "Explore"], skills: ["review"], plugins: [], capabilities: ["interrupt_receipt_v1", "msg_lifecycle_v1"], ...base()
    });
    let last = "";
    if (text.trimEnd().split("\n").at(-1).startsWith("/compact")) {
      send({ type: "system", subtype: "status", status: "compacting", ...base() });
      send({ type: "system", subtype: "compact_boundary", compact_metadata: { trigger: "manual", pre_tokens: 25_102, post_tokens: 873, duration_ms: 20 }, ...base() });
      persist("user", { role: "user", content: "This session is being continued from a previous conversation. Summary: compacted." }, randomUUID());
      result({ result: "", num_turns: 0 });
      turn = null;
      return void pump();
    }
    for (const [verb, rest] of parsePrompt(text)) {
      if (turn.interrupted) break;
      if (verb === "limit") {
        const reply = "You've hit your session limit · resets 11:59pm (UTC)";
        send({ type: "rate_limit_event", rate_limit_info: { status: "rejected", resetsAt: 4_102_444_740, rateLimitType: "five_hour", overageStatus: "rejected", isUsingOverage: false }, ...base() });
        const shell = { type: "assistant", message: { model: "<synthetic>", id: id("msg_"), type: "message", role: "assistant", content: [{ type: "text", text: reply }], stop_reason: "stop_sequence", stop_sequence: "", usage: usage(0) }, parent_tool_use_id: null, error: "rate_limit", ...base() };
        send(shell);
        result({ is_error: true, api_error_status: 429, result: reply, stop_reason: "stop_sequence" });
        last = null;
        break;
      }
      if (verb === "fail") {
        const reply = "API Error: 500 the fake was told to fail";
        send({ type: "assistant", message: { model: "<synthetic>", id: id("msg_"), type: "message", role: "assistant", content: [{ type: "text", text: reply }], stop_reason: "stop_sequence", stop_sequence: "", usage: usage(0) }, parent_tool_use_id: null, error: "server_error", ...base() });
        result({ is_error: true, api_error_status: 500, result: reply, stop_reason: "stop_sequence" });
        last = null;
        break;
      }
      const run = verbs[verb] ?? (() => say(`I do not know how to ${verb}`));
      const said = await run(rest, input);
      if (said === null) { last = null; break; }
      if (said) last = said;
    }
    if (turn.interrupted) {
      const note = { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] }, parent_tool_use_id: null, ...base(), timestamp: new Date().toISOString() };
      send(note);
      persist("user", note.message, note.uuid);
      result({ subtype: "error_during_execution", is_error: true, stop_reason: null, errors: [], terminal_reason: "aborted_streaming" });
    } else if (last !== null) result({ result: last });
    turn = null;
    void pump();
  }
}
