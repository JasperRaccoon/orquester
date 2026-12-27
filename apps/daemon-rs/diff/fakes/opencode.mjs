// A fake OpenCode: the CLI's catalogue commands and `opencode serve`, HTTP and server-sent events,
// shaped on test/fixtures/opencode. Sessions live in $HOME/.local/share/opencode/fake as JSON.
import { createServer } from "node:http";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fixture, gate, parsePrompt, recorder, rewriter, splitFirst } from "./lib.mjs";

const VERSION = "1.18.5";
const argv = process.argv.slice(2);
if (argv.includes("--version") || argv.includes("-v")) { console.log(VERSION); process.exit(0); }
const log = recorder("opencode");

const MODELS = { one: { id: "one", providerID: "fake", name: "Fake One", limit: { context: 200_000, output: 32_000 }, variants: { high: { reasoning: { effort: "high" } } } }, two: { id: "two", providerID: "fake", name: "Fake Two", limit: { context: 100_000, output: 8_000 } } };
const AGENTS = [{ name: "build", description: "Build agent", mode: "primary" }, { name: "plan", description: "Plan agent", mode: "primary" }];
const SKILLS = [{ name: "review", description: "Review a diff", location: "/skills/review/SKILL.md" }];
if (argv[0] === "models") console.log(Object.values(MODELS).map((model) => `fake/${model.id}\n${JSON.stringify(model, null, 2)}`).join("\n"));
else if (argv[0] === "agent") console.log(AGENTS.map((agent) => `${agent.name}\n${JSON.stringify(agent, null, 2)}`).join("\n"));
else if (argv[0] === "debug" && argv[1] === "config") console.log(JSON.stringify({ agent: {}, mode: {}, plugin: [], command: {}, username: "fake", keybinds: {} }, null, 2));
else if (argv[0] === "debug") console.log(JSON.stringify(SKILLS, null, 2));
else if (argv[0] === "serve") serve();
else { process.stdout.write("fake opencode ready\r\n"); process.stdin.on("data", () => undefined); process.stdin.on("end", () => process.exit(0)); }

let last = 0n;
/** Ids that sort by the moment they were made, as OpenCode's do. */
function id(prefix) {
  const now = BigInt(Date.now()) * 4096n;
  last = now > last ? now : last + 1n;
  return `${prefix}_${(last & 0xffffffffffffn).toString(16).padStart(12, "0")}${randomBytes(7).toString("hex")}`;
}

function serve() {
  const option = (name) => argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
  const password = process.env.OPENCODE_SERVER_PASSWORD;
  const STORE = join(process.env.XDG_DATA_HOME ?? join(homedir(), ".local/share"), "opencode", "fake");
  const sessions = new Map();
  const load = (sessionID) => {
    const file = join(STORE, `${sessionID}.json`);
    if (!sessions.has(sessionID) && existsSync(file)) sessions.set(sessionID, JSON.parse(readFileSync(file, "utf8")));
    return sessions.get(sessionID);
  };
  const save = (session) => { mkdirSync(STORE, { recursive: true }); writeFileSync(join(STORE, `${session.info.id}.json`), JSON.stringify(session)); };
  const listeners = new Set();
  const publish = (type, properties) => { for (const res of listeners) res.write(`data: ${JSON.stringify({ id: id("evt"), type, properties })}\n\n`); };
  const turns = new Map();
  const permissions = new Map();
  const questions = new Map();
  const create = (directory, body) => {
    const now = Date.now();
    const session = { info: { id: id("ses"), slug: "fake-session", version: VERSION, projectID: "4173abf0a7368b0cc827c84ad368eb37f1e51c49", directory, path: "", title: "New session", cost: 0, tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } }, ...body, time: { created: now, updated: now } }, messages: [] };
    sessions.set(session.info.id, session);
    save(session);
    return session;
  };
  const settle = (map, replied, requestID, value, extra) => {
    const entry = map.get(requestID);
    if (!entry) return null;
    map.delete(requestID);
    publish(replied, { sessionID: entry.request.sessionID, requestID, ...extra });
    entry.done(value);
    return true;
  };
  const notFound = (message) => ({ status: 404, body: { name: "NotFoundError", data: { message } } });

  async function route(method, path, query, body) {
    const directory = query.get("directory") ?? process.cwd();
    const [, first, second, third, fourth] = path.split("/");
    if (path === "/global/health") return { healthy: true, version: VERSION };
    if (path === "/provider") return { all: [{ id: "fake", name: "Fake", source: "config", env: [], options: {}, models: MODELS }], connected: ["fake"], default: { fake: "one" } };
    if (path === "/agent") return AGENTS;
    if (path === "/command") return [{ name: "init", description: "Initialise AGENTS.md", source: "command", hints: [] }, { name: "review", description: "Review a diff", source: "skill", hints: [] }];
    if (path === "/skill") return SKILLS;
    if (path === "/mcp") return {};
    if (path === "/permission") return [...permissions.values()].map((entry) => entry.request);
    if (path === "/question") return [...questions.values()].map((entry) => entry.request);
    if (first === "permission" && third === "reply") return settle(permissions, "permission.replied", second, body.reply, { reply: body.reply }) ?? notFound(`Permission request not found: ${second}`);
    if (first === "question" && third === "reply") return settle(questions, "question.replied", second, body.answers, { answers: body.answers }) ?? notFound(`Question request not found: ${second}`);
    if (first === "question" && third === "reject") return settle(questions, "question.rejected", second, null, {}) ?? notFound(`Question request not found: ${second}`);
    if (path === "/session/status") return Object.fromEntries([...turns.keys()].map((sessionID) => [sessionID, { type: "busy" }]));
    if (path === "/session" && method === "POST") { const session = create(directory, body); publish("session.created", { sessionID: session.info.id, info: session.info }); return session.info; }
    if (first !== "session") return { status: 404, body: { name: "NotFoundError", data: { message: path } } };
    const session = load(second);
    if (!session) return notFound(`Session not found: ${second}`);
    if (!third) {
      if (method === "PATCH") { Object.assign(session.info, body); save(session); publish("session.updated", { sessionID: second, info: session.info }); }
      if (method === "DELETE") { sessions.delete(second); return true; }
      return session.info;
    }
    if (third === "children") return [];
    if (third === "todo") return session.todos ?? [];
    if (third === "message") return fourth ? session.messages.find((message) => message.info.id === fourth) ?? notFound(`Message not found: ${fourth}`) : session.messages;
    if (third === "abort") { turns.get(second)?.cancel(); return true; }
    if (third === "fork") {
      const at = body.messageID ? session.messages.findIndex((message) => message.info.id === body.messageID) : session.messages.length;
      const copy = create(query.get("directory") ?? session.info.directory, { title: `${session.info.title} (fork)`, permission: session.info.permission });
      copy.messages = structuredClone(session.messages.slice(0, at < 0 ? undefined : at)).map((message) => {
        const messageID = id("msg");
        return { info: { ...message.info, id: messageID, sessionID: copy.info.id }, parts: message.parts.map((part) => ({ ...part, id: id("prt"), messageID, sessionID: copy.info.id })) };
      });
      save(copy);
      return copy.info;
    }
    if (third === "summarize") { await run(session, { messageID: id("msg"), model: { providerID: body.providerID, modelID: body.modelID }, compact: true });
      // The answer leaves on another connection than the events: they are read first, as with the real server's slower answer.
      await new Promise((done) => setTimeout(done, 200));
      return true;
    }
    if (third === "prompt_async") { void run(session, body); return { status: 204 }; }
    if (third === "command") { await run(session, { ...body, model: { providerID: "fake", modelID: "one" }, parts: [{ type: "text", text: `Command /${body.command} ${body.arguments}`.trim() }] }); return session.messages.at(-1); }
    return notFound(path);
  }

  const server = createServer(async (req, res) => {
    if (password && req.headers.authorization !== `Basic ${Buffer.from(`opencode:${password}`).toString("base64")}`) { res.writeHead(401).end(); return; }
    const url = new URL(req.url, "http://fake");
    let text = "";
    for await (const chunk of req) text += chunk;
    const body = text ? JSON.parse(text) : {};
    if (url.pathname === "/event") {
      log({ call: "GET /event", query: Object.fromEntries(url.searchParams) });
      res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
      res.write(`data: ${JSON.stringify({ id: id("evt"), type: "server.connected", properties: {} })}\n\n`);
      listeners.add(res);
      res.on("close", () => listeners.delete(res));
      return;
    }
    if (url.pathname !== "/global/health") log({ call: `${req.method} ${url.pathname}`, query: Object.fromEntries(url.searchParams), ...(text ? { body } : {}) });
    const answer = await route(req.method, url.pathname, url.searchParams, body);
    const status = answer?.status && typeof answer.status === "number" ? answer.status : 200;
    const content = status === 200 ? answer : answer.body;
    res.writeHead(status, { "content-type": "application/json" });
    res.end(content === undefined ? undefined : JSON.stringify(content));
  });
  server.listen(Number(option("port") ?? 0), option("hostname") ?? "127.0.0.1", () => process.stdout.write(`opencode server listening on http://127.0.0.1:${server.address().port}\n`));
  process.on("SIGTERM", () => process.exit(0));

  /** What the session's rules say of `permission` for `pattern`: the last rule that matches. */
  const ruleFor = (session, permission, pattern) => (session.info.permission ?? []).filter((rule) => (rule.permission === "*" || rule.permission === permission) && (rule.pattern === "*" || rule.pattern === pattern)).at(-1)?.action ?? "ask";

  async function run(session, prompt) {
    const sessionID = session.info.id;
    let cancel;
    const cancelled = new Promise((done) => { cancel = done; });
    const turn = { interrupted: false, cancel: () => { turn.interrupted = true; cancel(); } };
    turns.set(sessionID, turn);
    const text = (prompt.parts ?? []).filter((part) => part.type === "text").map((part) => part.text).join("\n");
    const user = { info: { id: prompt.messageID, role: "user", sessionID, time: { created: Date.now() }, agent: prompt.agent ?? "build", model: prompt.model }, parts: [] };
    session.messages.push(user);
    publish("message.updated", { sessionID, info: user.info });
    const put = (message, part) => {
      const full = { id: part.id ?? id("prt"), messageID: message.info.id, sessionID, ...part };
      const at = message.parts.findIndex((item) => item.id === full.id);
      if (at < 0) message.parts.push(full); else message.parts[at] = full;
      publish("message.part.updated", { sessionID, part: full, time: Date.now() });
      return full;
    };
    if (prompt.compact) put(user, { type: "compaction", auto: false });
    else for (const part of prompt.parts) put(user, part);
    publish("session.status", { sessionID, status: { type: "busy" } });
    const zero = { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } };
    const reply = { info: { id: id("msg"), parentID: user.info.id, role: "assistant", mode: user.info.agent, agent: user.info.agent, path: { cwd: session.info.directory, root: session.info.directory }, cost: 0, tokens: zero, modelID: prompt.model.modelID, providerID: prompt.model.providerID, ...(prompt.compact ? { summary: true } : {}), time: { created: Date.now() }, sessionID }, parts: [] };
    session.messages.push(reply);
    publish("message.updated", { sessionID, info: reply.info });
    put(reply, { type: "step-start", snapshot: "bba0205d2df6b02ea307ab7a9bde26abf877698e" });

    const stream = (type) => (words) => {
      const time = { start: Date.now() };
      const part = put(reply, { type, text: "", time });
      publish("message.part.delta", { sessionID, messageID: reply.info.id, partID: part.id, field: "text", delta: words });
      put(reply, { ...part, text: words, time: { ...time, end: Date.now() } });
    };
    const say = stream("text");
    const tool = async (name, input, permission, pattern, metadata, action) => {
      let part = put(reply, { type: "tool", tool: name, callID: id("call"), state: { status: "pending", input: {}, raw: "" } });
      const time = { start: Date.now() };
      part = put(reply, { ...part, state: { status: "running", input, time } });
      if (permission && ruleFor(session, permission, pattern) !== "allow") {
        const request = { id: id("per"), sessionID, permission, patterns: [pattern], metadata, always: [`${pattern.split(" ")[0]} *`], tool: { messageID: reply.info.id, callID: part.callID } };
        const answer = await Promise.race([new Promise((done) => { permissions.set(request.id, { request, done }); publish("permission.asked", request); }), cancelled]);
        if (answer === "always") (session.info.permission ??= []).push({ permission, pattern: "*", action: "allow" });
        if (!answer || answer === "reject") {
          put(reply, { ...part, state: { status: "error", input, error: turn.interrupted ? "Tool execution aborted" : "The user rejected permission to use this specific tool call.", time: { ...time, end: Date.now() } } });
          return false;
        }
      }
      const done = await action();
      if (done === undefined) { put(reply, { ...part, state: { status: "error", input, error: "Tool execution aborted", time: { ...time, end: Date.now() } } }); return false; }
      put(reply, { ...part, state: { status: "completed", input, output: done.output, title: done.title, metadata: done.metadata, time: { ...time, end: Date.now() } } });
      return true;
    };
    const verbs = {
      say,
      think: stream("reasoning"),
      bash: async (command) => {
        const ran = await tool("bash", { command, description: `Run ${command}` }, "bash", command, { command }, () => {
          let output = "";
          let exit = 0;
          try { output = execFileSync("/bin/sh", ["-c", command], { cwd: session.info.directory, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }); } catch (error) { output = `${error.stdout ?? ""}${error.stderr ?? ""}`; exit = error.status ?? 1; }
          return { output, title: command, metadata: { output, exit, truncated: false } };
        });
        if (!ran && !turn.interrupted) say("I was not allowed to run it.");
      },
      write: async (rest) => {
        const [file, words] = splitFirst(rest);
        const filePath = resolve(session.info.directory, file);
        const content = `${words}\n`;
        const existed = existsSync(filePath);
        const diff = `--- ${filePath}\n+++ ${filePath}\n@@ -0,0 +1 @@\n+${words}\n`;
        await tool("write", { filePath, content }, "edit", file, { filepath: filePath, diff }, () => {
          mkdirSync(join(filePath, ".."), { recursive: true });
          writeFileSync(filePath, content);
          return { output: "Wrote file successfully.", title: file, metadata: { filepath: filePath, exists: existed, diagnostics: {} } };
        });
      },
      ask: async () => {
        const list = [{ question: "Which colour?", header: "Colour", options: [{ label: "Red", description: "Warm" }, { label: "Blue", description: "Cold" }] }];
        let answers;
        await tool("question", { questions: list }, null, null, null, async () => {
          const request = { id: id("que"), sessionID, questions: list, tool: { messageID: reply.info.id, callID: reply.parts.at(-1).callID } };
          answers = await Promise.race([new Promise((done) => { questions.set(request.id, { request, done }); publish("question.asked", request); }), cancelled]);
          return answers ? { output: `User answered ${JSON.stringify(answers)}`, title: "Asked 1 question", metadata: { answers } } : undefined;
        });
        if (!turn.interrupted) say(`Answered ${JSON.stringify(answers)}`);
      },
      todo: async () => {
        const todos = [{ content: "First", status: "completed", priority: "medium" }, { content: "Second", status: "in_progress", priority: "medium" }];
        session.todos = todos;
        await tool("todowrite", { todos }, null, null, null, () => { publish("todo.updated", { sessionID, todos }); return { output: JSON.stringify(todos, null, 2), title: "1 todos", metadata: { todos, truncated: false } }; });
      },
      gate: (name) => gate(name, cancelled),
      wait: async () => { say("Working on it"); await cancelled; },
      die: () => { process.stderr.write("fatal: the fake was told to die\n"); process.exit(7); },
      replay: async (number) => {
        const lines = fixture("opencode", number);
        const first = lines.findIndex((line) => line.kind === "http" && line.data.path?.includes("/prompt_async"));
        const recorded = /\/session\/([^/]+)\//.exec(lines[first].data.path)[1];
        const rewrite = rewriter({ [recorded]: sessionID, [lines[first].data.requestBody.messageID]: user.info.id, "~/tmp/agent-chat-fixtures/opencode/repo": session.info.directory });
        for (const { kind, data } of lines.slice(first + 1)) {
          if (kind !== "sse") continue;
          const event = rewrite(data);
          if (event.type === "session.idle") break;
          if (event.properties?.info?.role === "user" || event.properties?.part?.messageID === user.info.id || !/^(message|todo|permission|question)\./.test(event.type)) continue;
          if (event.type === "permission.asked") { await new Promise((done) => { permissions.set(event.properties.id, { request: event.properties, done }); publish(event.type, event.properties); }); continue; }
          if (event.type === "question.asked") { await new Promise((done) => { questions.set(event.properties.id, { request: event.properties, done }); publish(event.type, event.properties); }); continue; }
          if (/\.(replied|rejected)$/.test(event.type)) continue;
          publish(event.type, event.properties);
          await new Promise((next) => setImmediate(next));
        }
      }
    };
    let failure = null;
    if (prompt.compact) say("The conversation in one line.");
    else for (const [verb, rest] of parsePrompt(text)) {
      if (turn.interrupted) break;
      if (verb === "fail" || verb === "limit") {
        failure = { name: "APIError", data: { message: verb === "fail" ? "the fake was told to fail" : "Rate limit exceeded: usage limit reached", statusCode: verb === "fail" ? 500 : 429, isRetryable: false } };
        break;
      }
      await (verbs[verb] ?? (() => say(`I do not know how to ${verb}`)))(rest);
    }
    if (turn.interrupted) failure = { name: "MessageAbortedError", data: { message: "Aborted" } };
    const tokens = { total: 1_044, input: 1_000, output: 44, reasoning: 0, cache: { read: 0, write: 0 } };
    if (!failure) put(reply, { type: "step-finish", reason: "stop", snapshot: "bba0205d2df6b02ea307ab7a9bde26abf877698e", tokens, cost: 0.001 });
    Object.assign(reply.info, { time: { ...reply.info.time, completed: Date.now() } }, failure ? { error: failure } : { finish: "stop", tokens, cost: 0.001 });
    if (failure) publish("session.error", { sessionID, error: failure });
    publish("message.updated", { sessionID, info: reply.info });
    if (prompt.compact) publish("session.compacted", { sessionID });
    session.info.time.updated = Date.now();
    save(session);
    turns.delete(sessionID);
    publish("session.status", { sessionID, status: { type: "idle" } });
    publish("session.idle", { sessionID });
  }
}
