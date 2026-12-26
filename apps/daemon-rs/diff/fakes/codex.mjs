// A fake Codex: `codex app-server`, NDJSON JSON-RPC without the `jsonrpc` field, shaped on
// test/fixtures/codex. Its threads live in $CODEX_HOME/sessions as one JSON file each.
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fixture, gate, id, onLines, parsePrompt, recorder, rewriter, send, splitFirst } from "./lib.mjs";
import { TS_DAEMON_DIR } from "../lib/paths.mjs";

const VERSION = "0.170.0";
const argv = process.argv.slice(2);
if (argv.includes("--version") || argv.includes("-V")) { console.log(`codex-cli ${VERSION}`); process.exit(0); }
const log = recorder("codex");
const HOME = process.env.CODEX_HOME ?? join(homedir(), ".codex");
if (!argv.includes("app-server")) {
  if (argv[0] === "login" && argv[1] === "status") { console.log("Logged in using ChatGPT"); process.exit(0); }
  process.stdout.write("fake codex ready\r\n");
  process.stdin.on("data", () => undefined);
  process.stdin.on("end", () => process.exit(0));
} else serve();

function serve() {
  const STORE = join(HOME, "sessions", "fake");
  const threads = new Map();
  const load = (threadId) => {
    if (!threads.has(threadId)) {
      const file = join(STORE, `${threadId}.json`);
      if (!existsSync(file)) return null;
      threads.set(threadId, JSON.parse(readFileSync(file, "utf8")));
    }
    return threads.get(threadId);
  };
  const save = (thread) => { mkdirSync(STORE, { recursive: true }); writeFileSync(join(STORE, `${thread.id}.json`), JSON.stringify(thread)); };
  const now = () => Date.now();
  const notify = (method, params) => send({ method, params, emittedAtMs: now() });
  let requestSeq = 0;
  const waiting = new Map();
  const ask = (method, params) => new Promise((done) => { const requestId = requestSeq++; waiting.set(requestId, { done, threadId: params.threadId }); send({ method, id: requestId, params }); });
  let turn = null;
  /** Kinds of request the person allowed for the session. */
  const remembered = new Set();

  /** What a home with a config.toml is asked about its setup: answered by the repo's own stand-in for that part of Codex. */
  let config = null;
  const setup = (frame) => {
    if (!config) {
      config = spawn(process.execPath, [join(TS_DAEMON_DIR, "src/agent-profile/adapters/codex/testing/fake-app-server.mjs"), "app-server"], { env: { ...process.env, CODEX_HOME: HOME }, stdio: ["pipe", "pipe", "inherit"] });
      onLines(config.stdout, (answer) => { if (answer.id !== "setup") send(answer); }, () => undefined);
      config.stdin.write(`${JSON.stringify({ id: "setup", method: "initialize", params: {} })}\n`);
    }
    config.stdin.write(`${JSON.stringify(frame)}\n`);
  };
  const probe = (method) => {
    const lines = fixture("codex", "10");
    const asked = lines.find((line) => line.dir === "send" && line.frame.method === method);
    const answer = asked && lines.find((line) => line.dir === "recv" && line.frame.id === asked.frame.id);
    return answer?.frame.result;
  };
  const view = (thread, turns = []) => ({
    id: thread.id, environments: [{ environmentId: "local", cwd: thread.cwd, runtimeWorkspaceRoots: [thread.cwd] }], extra: null, sessionId: thread.id, forkedFromId: thread.forkedFromId ?? null, parentThreadId: null, preview: thread.preview ?? "",
    ephemeral: false, historyMode: "paginated", modelProvider: "openai", model: thread.model, reasoningEffort: "medium", createdAt: thread.createdAt, updatedAt: thread.createdAt, status: { type: "idle" }, path: join(STORE, `${thread.id}.json`), cwd: thread.cwd, cliVersion: VERSION, originator: "orquester", source: "vscode", gitInfo: null, name: null, turns
  });
  const opened = (thread) => ({
    thread: view(thread), model: thread.model, modelProvider: "openai", serviceTier: null, cwd: thread.cwd, runtimeWorkspaceRoots: [thread.cwd], instructionSources: [], approvalPolicy: thread.approvalPolicy, approvalsReviewer: "user", sandbox: { type: "readOnly", networkAccess: false }, activePermissionProfile: null, reasoningEffort: "medium", multiAgentMode: "explicitRequestOnly"
  });
  const apply = (thread, params) => { for (const key of ["cwd", "model", "approvalPolicy"]) if (params[key]) thread[key] = params[key]; };

  const calls = {
    // The daemon asks for $HOME as the default account's CODEX_HOME and warns when Codex names another;
    // the warning races with the session's own events, so the fake names what is asked for.
    initialize: () => ({ userAgent: `orquester/${VERSION} (fake)`, codexHome: process.env.CODEX_HOME ?? homedir(), platformFamily: "unix", platformOs: "linux" }),
    "model/list": () => {
      const list = probe("model/list");
      return { ...list, data: list.data.filter((model) => ["gpt-5.5", "gpt-6-astra"].includes(model.id)).map((model) => ({ ...model, availabilityNux: null })) };
    },
    "skills/list": (params) => ({ data: (params.cwds ?? [process.cwd()]).map((cwd) => ({ cwd, skills: [], errors: [] })) }),
    "hooks/list": (params) => ({ data: [{ cwd: params.cwd ?? process.cwd(), hooks: [], warnings: [], errors: [] }] }),
    "plugin/installed": () => ({ marketplaces: [], plugins: [], remoteSyncError: null }),
    "thread/start": (params) => {
      const thread = { id: randomUUID(), cwd: process.cwd(), model: "gpt-5.5", approvalPolicy: "untrusted", createdAt: Math.floor(now() / 1000), turns: [] };
      apply(thread, params);
      threads.set(thread.id, thread);
      save(thread);
      setImmediate(() => notify("thread/started", { thread: view(thread) }));
      return opened(thread);
    },
    "thread/resume": (params) => { const thread = load(params.threadId); if (!thread) throw { code: -32600, message: `no rollout found for thread id ${params.threadId}` }; apply(thread, params); return opened(thread); },
    "thread/fork": (params) => {
      const source = load(params.threadId);
      if (!source) throw { code: -32600, message: `no rollout found for thread id ${params.threadId}` };
      const end = params.lastTurnId ? source.turns.findIndex((item) => item.id === params.lastTurnId) + 1 : source.turns.length;
      const thread = { ...structuredClone(source), id: randomUUID(), forkedFromId: source.id, turns: structuredClone(source.turns.slice(0, end)) };
      threads.set(thread.id, thread);
      save(thread);
      return opened(thread);
    },
    "thread/turns/list": (params) => {
      const thread = load(params.threadId);
      const data = thread ? [...thread.turns] : [];
      if (params.sortDirection !== "asc") data.reverse();
      return { data, nextCursor: null, backwardsCursor: null };
    },
    "thread/revert": (params) => {
      const thread = load(params.threadId);
      const at = thread.turns.findIndex((item) => item.id === params.beforeTurnId);
      if (at < 0) throw { code: -32600, message: "turn not found" };
      thread.turns = thread.turns.slice(0, at);
      save(thread);
      setImmediate(() => notify("thread/reverted", { threadId: thread.id }));
      return { thread: view(thread), turns: [], cursor: null };
    },
    "thread/rollback": (params) => { const thread = load(params.threadId); thread.turns = thread.turns.slice(0, thread.turns.length - params.numTurns); save(thread); return { thread: view(thread) }; },
    "thread/unsubscribe": () => ({ status: "unsubscribed" }),
    "thread/goal/get": () => ({ goal: null }),
    "thread/compact/start": (params) => { setImmediate(() => compact(load(params.threadId))); return {}; },
    "turn/start": (params) => {
      const thread = load(params.threadId);
      apply(thread, params);
      const current = { id: randomUUID(), items: [], itemsView: "notLoaded", status: "inProgress", error: null, startedAt: null, completedAt: null, durationMs: null };
      setImmediate(() => void run(thread, current, params));
      return { turn: current };
    },
    "turn/interrupt": () => { turn?.cancel(); return {}; },
    "mcpServerStatus/list": () => ({ data: [], nextCursor: null }),
    "config/mcpServer/reload": () => ({}),
    "account/logout": () => ({})
  };

  onLines(process.stdin, (frame) => {
    if (frame.method === undefined) {
      log({ answer: frame.result ?? frame.error });
      const entry = waiting.get(frame.id);
      waiting.delete(frame.id);
      if (entry) { notify("serverRequest/resolved", { threadId: entry.threadId, requestId: frame.id }); entry.done(frame.result ?? { decision: "decline" }); }
      return;
    }
    log({ call: frame.method, params: frame.params });
    if (frame.id === undefined) return;
    if (/^(config|skills|hooks|plugin|marketplace)\//.test(frame.method) && existsSync(join(HOME, "config.toml"))) return setup(frame);
    try {
      const result = calls[frame.method] ? calls[frame.method](frame.params ?? {}) : probe(frame.method);
      if (result === undefined) send({ id: frame.id, error: { code: -32601, message: `method not found: ${frame.method}` } });
      else send({ id: frame.id, result });
    } catch (error) {
      if (error instanceof Error) throw error;
      send({ id: frame.id, error });
    }
  }, () => process.exit(0));

  const usage = { totalTokens: 14_394, inputTokens: 14_339, cachedInputTokens: 5_504, cacheWriteInputTokens: 0, outputTokens: 55, reasoningOutputTokens: 0 };
  const started = (thread, current) => {
    current.startedAt = Math.floor(now() / 1000);
    notify("thread/status/changed", { threadId: thread.id, status: { type: "active", activeFlags: [] } });
    notify("turn/started", { threadId: thread.id, turn: { ...current } });
  };
  const ended = (thread, current, status, error = null) => {
    Object.assign(current, { status, error, completedAt: Math.floor(now() / 1000), durationMs: 50 });
    notify("thread/tokenUsage/updated", { threadId: thread.id, turnId: current.id, tokenUsage: { total: usage, last: usage, modelContextWindow: 258_400 } });
    notify("thread/status/changed", { threadId: thread.id, status: { type: "idle" } });
    save(thread);
    notify("turn/completed", { threadId: thread.id, turn: { ...current, items: [] } });
  };
  function compact(thread) {
    const current = { id: randomUUID(), items: [], itemsView: "notLoaded", status: "inProgress", error: null, startedAt: null, completedAt: null, durationMs: null };
    started(thread, current);
    const item = { type: "contextCompaction", id: randomUUID() };
    notify("item/started", { item, threadId: thread.id, turnId: current.id, startedAtMs: now() });
    notify("item/completed", { item, threadId: thread.id, turnId: current.id, completedAtMs: now() });
    ended(thread, current, "completed");
  }

  async function run(thread, current, params) {
    let cancel;
    const cancelled = new Promise((done) => { cancel = done; });
    turn = { interrupted: false, cancelled, cancel: () => { turn.interrupted = true; cancel(); } };
    const text = params.input.filter((item) => item.type === "text").map((item) => item.text).join("\n");
    thread.preview ||= text.slice(0, 80);
    thread.turns.push(current);
    started(thread, current);
    const at = { threadId: thread.id, turnId: current.id };
    const begin = (item) => notify("item/started", { item, ...at, startedAtMs: now() });
    const finish = (item) => { current.items.push(item); notify("item/completed", { item, ...at, completedAtMs: now() }); };
    const user = { type: "userMessage", id: randomUUID(), clientId: null, content: params.input.map((item) => (item.type === "text" ? { type: "text", text: item.text, text_elements: [] } : item)) };
    begin(user);
    finish(user);
    const say = (words) => {
      const item = { type: "agentMessage", id: id("msg_"), text: "", phase: "final_answer", memoryCitation: null, delivery: null, questions: null };
      begin(item);
      const middle = Math.ceil(words.length / 2);
      for (const delta of [words.slice(0, middle), words.slice(middle)].filter(Boolean)) notify("item/agentMessage/delta", { ...at, itemId: item.id, delta });
      finish({ ...item, text: words });
    };
    const free = thread.approvalPolicy === "never" || params.approvalPolicy === "never";
    const decide = async (method, extra) => {
      if (free || remembered.has(method)) return "accept";
      const answer = await Promise.race([ask(method, { ...at, startedAtMs: now(), ...extra }), cancelled.then(() => ({ decision: "cancel" }))]);
      if (answer.decision === "cancel") turn.cancel();
      if (answer.decision === "acceptForSession" || typeof answer.decision === "object") remembered.add(method);
      return answer.decision;
    };
    const accepted = (decision) => decision === "accept" || decision === "acceptForSession" || typeof decision === "object";

    const verbs = {
      say,
      think: (words) => {
        const item = { type: "reasoning", id: id("rs_"), summary: [], content: [] };
        begin(item);
        notify("item/reasoning/summaryPartAdded", { ...at, itemId: item.id, summaryIndex: 0 });
        notify("item/reasoning/summaryTextDelta", { ...at, itemId: item.id, summaryIndex: 0, delta: words });
        finish({ ...item, summary: [words] });
      },
      bash: async (command) => {
        const item = { type: "commandExecution", id: id("call_"), pluginId: null, scriptPath: null, command: `/usr/bin/bash -lc '${command}'`, cwd: thread.cwd, processId: null, source: "agent", status: "inProgress", commandActions: [{ type: "unknown", command }], aggregatedOutput: null, exitCode: null, durationMs: null };
        begin(item);
        const decision = await decide("item/commandExecution/requestApproval", { kind: "command", itemId: item.id, environmentId: "local", command: item.command, cwd: thread.cwd, commandActions: item.commandActions, proposedExecpolicyAmendment: command.split(" "), availableDecisions: ["accept", { acceptWithExecpolicyAmendment: { execpolicy_amendment: command.split(" ") } }, "cancel"] });
        if (!accepted(decision)) { finish({ ...item, status: "declined" }); if (!turn.interrupted) say("I was not allowed to run it."); return; }
        let output = "";
        let exitCode = 0;
        try { output = execFileSync("/bin/sh", ["-c", command], { cwd: thread.cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }); } catch (error) { output = `${error.stdout ?? ""}${error.stderr ?? ""}`; exitCode = error.status ?? 1; }
        notify("item/commandExecution/outputDelta", { ...at, itemId: item.id, delta: output });
        finish({ ...item, status: exitCode === 0 ? "completed" : "failed", aggregatedOutput: output, exitCode, durationMs: 1 });
      },
      write: async (rest) => {
        const [file, content] = splitFirst(rest);
        const path = resolve(thread.cwd, file);
        const fresh = !existsSync(path);
        const before = fresh ? "" : readFileSync(path, "utf8");
        const diff = fresh ? `${content}\n` : `@@ -1 +1 @@\n-${before}+${content}\n`;
        const item = { type: "fileChange", id: id("call_"), changes: [{ path, kind: fresh ? { type: "add" } : { type: "update", move_path: null }, diff }], status: "inProgress" };
        begin(item);
        const decision = await decide("item/fileChange/requestApproval", { itemId: item.id, reason: null, grantRoot: null });
        if (!accepted(decision)) { finish({ ...item, status: "declined" }); return; }
        mkdirSync(join(path, ".."), { recursive: true });
        writeFileSync(path, `${content}\n`);
        finish({ ...item, status: "completed" });
      },
      ask: async () => {
        const questions = [{ id: "colour", header: "Colour", question: "Which colour?", isOther: true, isSecret: false, options: [{ label: "Red", description: "Warm" }, { label: "Blue", description: "Cold" }] }];
        const answer = await Promise.race([ask("item/tool/requestUserInput", { ...at, itemId: id("call_"), questions, isBlocking: true, autoResolutionMs: null }), cancelled.then(() => ({ answers: {} }))]);
        if (Object.keys(answer.answers ?? {}).length === 0) await cancelled; // An interrupt answers first, then stops the turn.
        if (!turn.interrupted) say(`Answered ${JSON.stringify(answer.answers)}`);
      },
      later: (question) => { const item = { type: "agentMessage", id: id("msg_"), text: question, phase: null, memoryCitation: null, delivery: "async", questions: [{ title: question, options: ["Red", "Blue"] }] }; begin({ ...item, text: "" }); finish(item); },
      plan: (words) => { const item = { type: "plan", id: `${current.id}-plan`, text: "" }; begin(item); notify("item/plan/delta", { ...at, itemId: item.id, delta: words }); finish({ ...item, text: `# Plan\n\n- ${words}\n` }); },
      todo: () => notify("turn/plan/updated", { ...at, explanation: null, plan: [{ step: "First", status: "completed" }, { step: "Second", status: "inProgress" }] }),
      gate: (name) => gate(name, cancelled),
      wait: async () => { say("Working on it"); await cancelled; },
      die: () => { process.stderr.write("fatal: the fake was told to die\n"); process.exit(7); },
      replay: async (number) => {
        const lines = fixture("codex", number);
        const first = lines.findIndex((line) => line.dir === "send" && line.frame.method === "turn/start");
        const recordedTurn = lines.slice(first).find((line) => line.dir === "recv" && line.frame.method === "turn/started").frame.params.turn.id;
        const rewrite = rewriter({ [lines[first].frame.params.threadId]: thread.id, [recordedTurn]: current.id, "~/tmp/agent-chat-fixtures/codex/repo": thread.cwd });
        for (const { dir, frame } of lines.slice(first + 1)) {
          if (dir !== "recv" || !frame.method) continue;
          if (frame.method === "turn/completed") break;
          if (["turn/started", "thread/status/changed", "thread/started", "serverRequest/resolved"].includes(frame.method) || frame.params?.item?.type === "userMessage") continue;
          if (frame.id !== undefined) await ask(frame.method, rewrite(frame.params));
          else { const out = rewrite(frame); if (out.method === "item/completed") current.items.push(out.params.item); send({ ...out, emittedAtMs: now() }); }
          await new Promise((next) => setImmediate(next));
        }
      }
    };
    let failed = null;
    for (const [verb, rest] of parsePrompt(text)) {
      if (turn.interrupted) break;
      if (verb === "fail" || verb === "limit") {
        failed = verb === "fail"
          ? { message: "the fake was told to fail", codexErrorInfo: "other", additionalDetails: null }
          : { message: "You've hit your usage limit. Try again later.", codexErrorInfo: "usageLimitExceeded", additionalDetails: null };
        notify("error", { ...at, error: failed, willRetry: false });
        break;
      }
      await (verbs[verb] ?? (() => say(`I do not know how to ${verb}`)))(rest);
    }
    ended(thread, current, turn.interrupted ? "interrupted" : failed ? "failed" : "completed", failed);
    turn = null;
  }
}
