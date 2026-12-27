// Golden vectors of a running query(): scenarios played on the SDK against a CLI stand-in, with everything either side
// sees recorded per channel. `query_test.rs` plays the same scenarios on the crate, on a paused clock.
//   env -i HOME=/tmp PATH="$PATH" node query.mjs [scenario]
import { FakeCli, INIT, never, sdk, tick, writeGolden } from "./fake.mjs";

const SETTLE = 15;
const F = "$fn";
const text = (e) => (e instanceof Error ? e.message : String(e));
const described = (e) => (e instanceof Error ? { name: e.name, message: e.message, ...e, ...(e instanceof sdk.AbortError && { abort: true }) } : { thrown: String(e) });
const failure = ({ message, name, ...props }) => Object.assign(new Error(message), name && { name }, props);

const play = async (scene) => {
  const log = {};
  let step = 0;
  let since = Date.now();
  const note = (channel, ...what) => {
    const late = Math.round((Date.now() - since) / 100) / 10;
    (log[channel] ??= []).push([late > 0 ? `${step}+${late}s` : `${step}`, ...what]);
  };
  const ids = new Map();
  const known = (id) => ids.get(id) ?? (ids.set(id, `#${ids.size + 1}`), ids.get(id));
  const asked = {}; // The SDK's last request of each subtype.
  const gates = [];
  const transports = {};
  let cli;

  const auto = { initialize: { ok: INIT }, "*": { ok: {} }, ...scene.auto };
  const settle = (frame, how) => {
    const response = "ok" in how ? { subtype: "success", request_id: frame.request_id, response: how.ok, ...how.beside } : "fail" in how ? { subtype: "error", request_id: frame.request_id, error: how.fail } : { ...how.raw, request_id: frame.request_id };
    cli.send({ type: "control_response", response });
  };
  const onFrame = (frame) => {
    if (frame.type === "control_request") {
      asked[frame.request.subtype] = frame;
      note("stdin", { ...frame, request_id: known(frame.request_id) });
      const how = auto[frame.request.subtype] ?? (frame.request.subtype in auto ? null : auto["*"]);
      if (how) settle(frame, how);
    } else note("stdin", frame);
  };

  const answers = Object.fromEntries(Object.entries(scene.answers ?? {}).map(([k, v]) => [k, [...v]]));
  const callback = (name) => async (...args) => {
    const { signal, ...rest } = args.at(-1);
    note("callback", name, ...args.slice(0, -1).map((a) => a ?? null), rest, ...(signal.aborted ? ["already aborted"] : []));
    signal.addEventListener("abort", () => note("callback", `${name} aborted`, String(signal.reason)));
    const how = answers[name]?.shift() ?? { value: {} };
    if (how.wait) await tick(how.wait);
    if (how.until === "go") await new Promise((go) => gates.push(go));
    if (how.until === "abort") await new Promise((go) => signal.addEventListener("abort", go));
    if ("throw" in how) throw new Error(how.throw);
    return how.value;
  };
  const instance = (name) => ({
    connect(transport) {
      note("mcp", name, "connect");
      transports[name] = transport;
      transport.onmessage = (message) => note("mcp", name, "message", message);
      transport.onclose = () => note("mcp", name, "onclose");
      const how = scene.connect?.[name];
      return how === "fails" ? Promise.reject(new Error("no connect")) : how === "hangs" ? new Promise(() => {}) : Promise.resolve();
    },
    async close() {
      note("mcp", name, "close");
    }
  });
  const servers = (given) => Object.fromEntries(Object.entries(given).map(([key, s]) => [key, s.type === "sdk" ? { ...s, instance: instance(s.instance) } : s]));

  const options = { ...scene.options };
  if (options.canUseTool) options.canUseTool = callback("canUseTool");
  if (options.onUserDialog) options.onUserDialog = callback("onUserDialog");
  if (options.onElicitation) options.onElicitation = callback("onElicitation");
  if (options.mcpServers) options.mcpServers = servers(options.mcpServers);
  let hooks = 0;
  if (options.hooks) options.hooks = Object.fromEntries(Object.entries(options.hooks).map(([event, matchers]) => [event, matchers.map((m) => ({ ...m, hooks: m.hooks.map(() => callback(`hook_${hooks++}`)) }))]));
  const controller = new AbortController();
  controller.signal.addEventListener("abort", () => note("controller", "aborted", text(controller.signal.reason)));
  if (scene.aborted) controller.abort();

  const queue = [];
  let wake = () => {};
  const push = (item) => (queue.push(item), wake());
  let prompt = scene.prompt;
  if (typeof prompt !== "string") {
    for (const item of prompt?.items ?? []) push({ value: item });
    if (prompt?.then === "end") push({ end: true });
    if (prompt?.then === "fail") push({ fail: "stream failed" });
    prompt = { [Symbol.asyncIterator]: () => ({
      async next() {
        note("prompt", "pull");
        while (queue.length === 0) await new Promise((go) => (wake = go));
        const { value, end, fail } = queue.shift();
        if (fail) throw new Error(fail);
        return end ? { done: true, value: undefined } : { done: false, value };
      }
    }) };
  }

  const settled = (channel, label, promise) => promise.then(
    (value) => note(channel, label, value === undefined ? {} : { ok: value }),
    (error) => note(channel, label, { error: described(error) })
  );
  const finish = () => {
    let q;
    try {
      q = sdk.query({ prompt, options: { pathToClaudeCodeExecutable: "/x/claude", env: {}, abortController: controller, ...options, spawnClaudeCodeProcess: (o) => {
        if (scene.spawnThrows) throw new Error("cannot spawn");
        note("process", "spawned");
        o.signal.addEventListener("abort", () => note("process", "signal aborted"));
        cli = new FakeCli(o, onFrame);
        cli.on("stdin-end", () => note("stdin", "EOF"));
        const kill = cli.kill.bind(cli);
        cli.kill = (signal) => (note("process", "kill", signal), kill(signal));
        return cli;
      } } });
    } catch (e) {
      note("query", { error: described(e) });
    }
    return q;
  };
  const q = finish();
  if (!q) return log;
  const stream = async (name) => {
    for (;;) {
      try {
        const { done, value } = await q.next();
        if (done) return note(name, "done");
        note(name, "message", value);
      } catch (e) {
        note(name, { error: described(e) });
        return;
      }
    }
  };
  const ops = {
    send: (...frames) => frames.forEach((f) => cli.stdout.write(JSON.stringify(f) + "\n")),
    write: (raw) => cli.stdout.write(raw),
    bytes: (...raw) => cli.stdout.write(Buffer.from(raw)),
    settle: (subtype, how) => settle(asked[subtype], how),
    exit: (code, signal = null) => cli.exit(code, signal),
    "exit-event": (code, signal = null) => ((cli.exitCode = code), (cli.signalCode = signal), cli.emit("exit", code, signal)),
    "exit-on-eof": (ms, code) => cli.on("stdin-end", () => setTimeout(() => cli.exit(code), ms)),
    "stdout-end": () => cli.stdout.end(),
    "stdout-fails": (e) => cli.stdout.destroy(failure(e)),
    "process-error": (e) => cli.emit("error", failure(e)),
    set: (props) => Object.assign(cli, props),
    "stdin-breaks": () => (cli.stdin._write = (_c, _e, done) => done(failure({ message: "write EPIPE", code: "EPIPE" }))),
    call: (label, method, ...args) => void settled("calls", label, q[method](...args)),
    "set-servers": (label, given) => void settled("calls", label, q.setMcpServers(servers(given))),
    "stream-input": (label, ...items) => void settled("calls", label, q.streamInput((async function* () { yield* items; })())),
    read: (name) => void stream(name),
    next: (label) => void settled("calls", label, q.next().then(({ done, value }) => (done ? "done" : value))),
    return: (label) => void settled("calls", label, q.return().then(() => undefined)),
    throw: (label) => void settled("calls", label, q.throw(new Error("thrown in")).then(() => undefined)),
    close: () => q.close(),
    abort: (reason) => controller.abort(reason && new Error(reason)),
    go: () => gates.splice(0).forEach((go) => go()),
    push: (value) => push({ value }),
    "push-end": () => push({ end: true }),
    "push-fail": (fail) => push({ fail }),
    "mcp-send": (name, message) => void settled("mcp", `${name} sent`, transports[name].send(message)),
    "mcp-close": (name) => void settled("mcp", `${name} closed`, transports[name].close())
  };
  for (const [op, ...args] of scene.steps) {
    step += 1;
    since = Date.now();
    if (op === "wait") {
      await tick(args[0]);
      continue;
    }
    // What a group does happens in one go.
    for (const [name, ...given] of op === "together" ? args : [[op, ...args]]) ops[name](...given);
    await tick(SETTLE);
  }
  step = "end";
  since = Date.now();
  q.close();
  if (cli?.exitCode === null) cli.exit(0);
  await tick(SETTLE);
  return log;
};

const scenes = [];
const scene = (name, steps, rest = {}) => scenes.push({ name, ...rest, steps });
const result = (o = {}) => ({ type: "result", subtype: "success", is_error: false, ...o });
const user = (content) => ({ type: "user", session_id: "", parent_tool_use_id: null, message: { role: "user", content } });
const ask = (request_id, request) => ({ type: "control_request", request_id, request });
const tool = (id, name = "Bash", more = {}) => ask(id, { subtype: "can_use_tool", tool_name: name, input: { id }, tool_use_id: `tu-${id}`, ...more });
const hook = (id, callback_id, input, more = {}) => ask(id, { subtype: "hook_callback", callback_id, input, ...more });
const mcp = (id, message, server_name = "k") => ask(id, { subtype: "mcp_message", server_name, message: { jsonrpc: "2.0", ...message } });
const cancel = (request_id) => ({ type: "control_cancel_request", request_id });
const mute = { auto: { initialize: null, "*": null } };
const one = (behaviour) => ({ auto: { "*": behaviour } });
const init = ["call", "init", "initializationResult"];
const start = ["read", "messages"];
const canUseTool = { options: { canUseTool: F } };
const k = { options: { mcpServers: { k: { type: "sdk", name: "other", instance: "k" } } } };

// Messages.
scene("what is a message", [start, ...[{ type: "assistant", x: 1 }, { type: "keep_alive" }, { type: "system", subtype: "init" }, { type: "control_response", response: { subtype: "success", request_id: "nope" } }, cancel("nope"), { type: "transcript_mirror", filePath: "/x", entries: [] }, { type: "streamlined_text", text: "x" }, { type: "unknown", a: 1.5 }, { foo: 1 }, 5, [1], "str", true, { type: "system", subtype: "session_state_changed", state: "idle" }, result(), { type: "" }].map((m) => ["send", m]), ["exit", 0]]);
scene("a null line", [start, init, ["write", "null\n"], ["send", { type: "after" }], ["exit", 0]]);
scene("a null line with everything pending", [start, init, ["send", tool("r1", "A"), mcp("m1", { id: 1, method: "slow" })], ["write", "null\n"], ["call", "model", "setModel", "x"], ["wait", 500], ["go"], ["exit", 0]], { ...mute, options: { canUseTool: F, ...k.options }, answers: { canUseTool: [{ until: "go", value: { behavior: "allow" } }] } });
scene("a null line, and the process stays", [start, ["write", "null\n"], ["wait", 8000]]);
scene("a null line, then close", [start, ["write", "null\n"], ["close"], ["exit", 1]]);
scene("a control response without a response", [start, ["send", { type: "control_response" }], ["exit", 0]]);
scene("lines", [start, ["write", "\n  \n"], ["write", '  {"type":"spaced"}  \r\n'], ["write", '{"type":"spl'], ["write", 'it","u":"\\u2028 é😀"}\n{"type":"b"}\n'], ["write", '{"type":"a","t":"x\u2028y"}\n{"type":"b"}\r{"type":"c"}\u2029{"type":"d"}\n{"a":1}{"b":2}\nnull junk\n[1,\n'], ["write", '{"type":"x"}\r'], ["write", '\n{"type":"y"}\n'], ["bytes", 0x7b, 0x22, 0x74, 0x22, 0x3a, 0x22, 0xff, 0x22, 0x7d, 10], ["bytes", 0x7b, 0x22, 0x74, 0x22, 0x3a, 0x22, 0xc3], ["bytes", 0xa9, 0x22, 0x7d, 10], ["write", '\u00a0{}\n\ufeff{}\n\t{"tab":1}\n\u000b{}\n1e5\n01\n{}x\n -5 \n'], ["write", "not json at all\n"], ["write", '{"type": broken\n'], ["write", '\ufeff{"type":"bom"}\n'], ["write", '{"type":"last without newline"}'], ["exit", 0]]);
scene("messages wait for the reader", [["send", { type: "a" }, { type: "b" }], ["send", { type: "c" }], start, ["exit", 0]]);
scene("two readers take turns", [["next", "one"], ["next", "two"], ["send", { type: "a" }], ["send", { type: "b" }], ["next", "three"], ["return", "return"], ["exit", 0], ["next", "four"]]);

// The end.
scene("exit 0", [start, init, ["exit", 0], ["call", "late", "setModel", "x"], init, ["next", "again"]]);
scene("exit 3", [start, init, ["call", "model", "setModel", "x"], ["exit", 3], ["call", "late", "setModel", "y"], init, ["next", "again"]]);
scene("exit 3, requests pending", [start, init, ["call", "model", "setModel", "x"], ["exit", 3], init], mute);
scene("killed, requests pending", [start, init, ["exit", null, "SIGKILL"]], mute);
scene("exit 0, requests pending", [start, init, ["call", "interrupt", "interrupt"], ["exit", 0], init], mute);
scene("exit 4 unread", [init, ["exit", 4], ["next", "one"], ["next", "two"], ["call", "model", "setModel", "x"], init]);
scene("exit after an error result", [start, ["send", result({ subtype: "error_max_turns", is_error: true, errors: ["boom", "x"] })], ["exit", 1]]);
scene("exit after an API error", [start, ["send", result({ is_error: true, result: "API Error" })], ["exit", 1]]);
scene("exit after an error result without a text", [start, ["send", result({ is_error: true })], ["exit", 1]]);
for (const [name, end] of Object.entries({ "an empty text": { result: "" }, "no errors": { subtype: "error_x", errors: [] }, "spaced errors": { subtype: "error_x", errors: [" a ", " ", "", "b\n"] }, "blank errors": { subtype: "error_x", errors: [" "] }, "a spaced text": { result: "  r\n" }, "a blank text": { result: "  " }, "no subtype": { subtype: undefined, errors: ["e"], result: "r" }, "a truthy flag": { is_error: "yes", result: "r" } }))
  scene(`exit after an error result with ${name}`, [start, ["send", result({ is_error: true, ...end })], ["exit", 1]]);
scene("exit 0 after an error result", [start, ["send", result({ is_error: true, result: "API Error" })], ["exit", 0]]);
scene("exit after an error result and more", [start, ["send", result({ is_error: true, result: "API Error" }), { type: "assistant" }], ["exit", 1]]);
scene("exit after an error result without errors", [start, ["send", result({ is_error: true, subtype: "error_x" })], ["exit", 1]]);
scene("exit after an error result and an idle state", [start, ["send", result({ is_error: true, result: "R" }), { type: "system", subtype: "session_state_changed", state: "idle" }], ["exit", 1]]);
scene("killed after an error result and a keep-alive", [start, ["send", result({ is_error: true, result: "R" }), { type: "keep_alive" }], ["exit", null, "SIGTERM"]]);
scene("exit after an error result and an earlier good one", [start, ["send", result({ is_error: true, result: "R" }), result()], ["exit", 1]]);
scene("the exit comes first", [start, ["exit-event", 0], ["send", { type: "a" }], ["wait", 3000], ["stdout-end"]]);
scene("a bad exit comes first", [start, ["exit-event", 2], ["send", { type: "a" }], ["call", "model", "setModel", "x"], ["stdout-end"]]);
scene("the output ends first", [start, ["stdout-end"], ["call", "model", "setModel", "x"], ["wait", 3000], ["exit-event", 2]]);
scene("the output fails", [start, init, ["stdout-fails", { message: "read EIO", code: "EIO" }], ["wait", 500], ["exit", 0]]);
for (const [name, error] of Object.entries({ "the program is missing": { message: "spawn /x/claude ENOENT", code: "ENOENT", syscall: "spawn /x/claude", errno: -2 }, "the program cannot run": { message: "spawn /x/claude EACCES", code: "EACCES", syscall: "spawn /x/claude", errno: -13 }, "another spawn failure": { message: "nope", code: "ESPAWN", syscall: "spawn claude" }, "a coded process error": { message: "nope", code: "ECODE" }, "a process error": { message: "odd" } }))
  scene(name, [start, init, ["send", { type: "a" }], ["process-error", error], ["exit", 5]], mute);
scene("the script is missing", [start, ["process-error", { message: "spawn node ENOENT", code: "ENOENT", syscall: "spawn node" }]], { options: { pathToClaudeCodeExecutable: "/x/cli.js" } });
scene("an existing program is not found", [start, ["process-error", { message: "spawn /bin/sh ENOENT", code: "ENOENT", syscall: "spawn /bin/sh" }]], { options: { pathToClaudeCodeExecutable: "/bin/sh" } });
scene("an existing script is not found", [start, ["process-error", { message: "spawn node ENOENT", code: "ENOENT", syscall: "spawn node" }]], { options: { pathToClaudeCodeExecutable: "/tmp/../x.js" } });
scene("the spawner throws", [], { spawnThrows: true });

// Closing.
scene("close, and the process stays", [start, init, ["call", "one", "interrupt"], ["together", ["close"], ["call", "two", "interrupt"]], ["send", { type: "late" }], ["wait", 9000], ["call", "three", "interrupt"], ["close"]], mute);
scene("close, and the process exits", [start, ["exit-on-eof", 300, 0], ["together", ["close"], ["close"]], ["wait", 3000]]);
scene("close, and the process exits badly", [start, ["exit-on-eof", 300, 1], ["close"], ["wait", 3000]]);
scene("close with unread messages", [["send", { type: "a" }, { type: "b" }], ["close"], start, ["wait", 3000]]);
scene("close before the answer to initialize", [init, ["call", "models", "supportedModels"], start, ["close"], init, ["wait", 2500]], mute);
scene("close at once", [["together", init, ["close"], start], ["wait", 2500]]);
scene("close at once with a prompt", [["together", ["close"], start], ["wait", 2500]], { prompt: "hi" });
scene("a process error after close", [start, ["together", ["close"], ["send", { type: "x" }], ["process-error", { message: "zzz" }]], ["exit", 9]]);
scene("return", [["send", { type: "a" }, { type: "b" }], ["next", "first"], ["return", "return"], ["wait", 1000], ["exit", 0], ["next", "next"], ["call", "interrupt", "interrupt"]]);
scene("return, and the process stays", [["return", "return"], ["wait", 8000], ["return", "again"]]);
scene("throw", [["send", { type: "a" }], ["throw", "throw"], ["wait", 1000], ["exit", 0], ["next", "next"]]);
scene("return with a read pending", [["next", "next"], ["return", "return"], ["exit", 0]]);
scene("return after the end", [["exit", 3], ["return", "return"], ["next", "next"]]);

// Aborting.
scene("abort, and the process stays", [start, ["call", "one", "interrupt"], ["together", ["abort"], ["call", "two", "interrupt"]], ["send", { type: "late" }], ["wait", 8000]], { auto: { "*": null } });
scene("abort with a reason before the answer to initialize", [start, init, ["abort", "why"], ["wait", 500], ["exit", 143]], mute);
scene("abort, and the process exits 0", [start, ["exit-on-eof", 300, 0], ["abort"], ["wait", 1000]]);
scene("aborted before", [init, start, ["wait", 100], ["exit", 0], init], { aborted: true });
scene("aborted before, with a prompt", [start, ["wait", 9000]], { aborted: true, prompt: "hi" });
scene("abort with unread messages", [["send", { type: "a" }, { type: "b" }], ["abort"], start, ["exit", 0]]);
scene("requests after an abort", [start, ["abort"], ...[["interrupt"], ["setModel", "x"], ["mcpServerStatus"], ["getContextUsage"], ["initializationResult"], ["supportedModels"], ["readFile", "x"], ["backgroundTasks"], ["stopTask", "x"], ["reinitialize"]].map((c) => ["call", c[0], ...c]), ["exit", 0], ["call", "late", "interrupt"]]);
scene("abort after a bad exit", [start, ["exit-event", 3], ["abort"], ["stdout-end"]]);
scene("abort after the output's end", [start, ["stdout-end"], ["abort"], ["exit-event", 3]]);
scene("a process error after an abort", [start, ["together", ["abort"], ["process-error", { message: "The operation was aborted", name: "AbortError", code: "ABORT_ERR" }]], ["exit", 3]]);
scene("abort, the output's end, then an exit", [start, init, ["call", "model", "setModel", "x"], ["abort"], ["stdout-end"], ["wait", 200], ["exit-event", 0]], mute);
scene("a process error after an abort and the output's end", [start, ["stdout-end"], ["abort"], ["process-error", { message: "late" }]]);
scene("a process error after the output's end", [start, ["stdout-end"], ["process-error", { message: "late" }], ["exit-event", 3]]);
scene("a process error after the exit event", [start, ["exit-event", 3], ["process-error", { message: "late" }], ["stdout-end"]]);
scene("an error result, an abort and an exit", [start, ["send", result({ is_error: true, result: "R" })], ["abort"], ["exit", 1]]);
scene("an error result, the output's end, an abort and an exit", [start, ["send", result({ is_error: true, result: "R" })], ["stdout-end"], ["abort"], ["exit-event", 1]]);
scene("an error result and a process error", [start, ["send", result({ is_error: true, result: "R" })], ["process-error", { message: "odd" }]]);
scene("a process error, and no exit", [start, init, ["process-error", { message: "odd" }], ["call", "model", "setModel", "x"], ["wait", 8000]]);
scene("abort after the end", [start, ["exit", 0], ["abort"]]);
scene("a process error, then an exit", [start, ["process-error", { message: "first" }], ["exit", 5]]);
scene("abort, then close", [start, ["abort"], ["close"], ["wait", 8000]]);
scene("abort, then close and an exit", [start, ["abort"], ["close"], ["exit", 0], ["wait", 3000]]);
scene("abort twice, with an exit between", [start, ["abort"], ["exit", 1], ["abort"], ["wait", 3000]]);
scene("close, then abort", [start, ["close"], ["abort"], ["wait", 8000]]);

// The prompt.
scene("a text", [start, ["send", { type: "assistant" }], ["send", result()], ["send", { type: "late" }], ["call", "model", "setModel", "x"], ["exit", 0]], { prompt: "hi" });
scene("a text before the answer to initialize", [start, ["settle", "initialize", { ok: INIT }], ["send", result()], ["exit", 0]], { ...mute, prompt: "hi" });
scene("a text, and initialize fails", [start, init, ["wait", 500], ["exit", 0]], { prompt: "hi", auto: { initialize: { fail: "x" } } });
scene("a text and hooks", [start, ["send", result()], ["send", result()], ["exit", 0]], { prompt: "hi", options: { hooks: { Stop: [{ hooks: [F] }] } } });
scene("a text and a task", [start, ["send", { type: "system", subtype: "task_started", task_id: "t", task_type: "local_agent" }, result()], ["send", { type: "system", subtype: "task_notification", task_id: "t", status: "completed" }], ["exit", 0]], { ...canUseTool, prompt: "hi" });
scene("messages", [start, ["send", result()], ["exit", 0]], { prompt: { items: [user("a"), { ...user([{ type: "text", text: "b" }]), uuid: "u1", extra: "\u2028é" }], then: "end" } });
for (const [name, options] of Object.entries({ canUseTool: { canUseTool: F }, onUserDialog: { onUserDialog: F }, onElicitation: { onElicitation: F }, "no hooks": { hooks: {} }, "an empty matcher": { hooks: { Stop: [] } }, "a matcher without hooks": { hooks: { Stop: [{ hooks: [] }] } }, hooks: { hooks: { Stop: [{ hooks: [F] }] } }, "a process server": { mcpServers: { s: { command: "x" } } }, "an SDK server": k.options, "stream input": { permissionPromptToolName: "t" } }))
  scene(`messages and ${name}`, [start, ["wait", 300], ["send", result()], ["send", result()], ["exit", 0]], { options, prompt: { items: [user("a")], then: "end" } });
scene("no messages", [start, ["exit", 0]], { prompt: { then: "end" } });
scene("no messages and canUseTool", [start, ["exit", 0]], { ...canUseTool, prompt: { then: "end" } });
scene("the last message comes after a result", [start, ["push", user("a")], ["send", result()], ["push", user("b")], ["push-end"], ["exit", 0]], canUseTool);
scene("the messages' end waits, and the process exits", [start, ["exit", 0]], { ...canUseTool, prompt: { items: [user("a")], then: "end" } });
scene("the messages' end waits, and the query closes", [start, ["close"], ["wait", 2500]], { ...canUseTool, prompt: { items: [user("a")], then: "end" } });
scene("the messages fail", [start, init, ["wait", 500], ["exit", 0]], { prompt: { items: [user("a")], then: "fail" } });
scene("the messages fail, and the process stays", [start, ["wait", 8000]], { prompt: { items: [user("a")], then: "fail" } });
scene("messages before the answer to initialize", [start, ["settle", "initialize", { ok: INIT }]], { ...mute, prompt: { items: [user("a")], then: "end" } });
scene("messages, and initialize fails", [start, ["wait", 300]], { prompt: { items: [user("a")], then: "end" }, auto: { initialize: { fail: "x" } } });
scene("a message after close", [start, ["push", user("a")], ["close"], ["push", user("b")], ["exit", 0]]);
scene("a message after the exit", [start, ["push", user("a")], ["exit", 0], ["push", user("b")]]);
scene("a message after an abort", [start, ["push", user("a")], ["abort"], ["push", user("b")], ["exit", 0]]);
scene("a message after the exit event", [start, ["exit-event", 0], ["push", user("x")], ["stdout-end"]]);
scene("a message after a bad exit event", [start, ["exit-event", 3], ["push", user("x")], ["stdout-end"]]);
scene("more input", [start, ["stream-input", "input", user("x"), user("y")], ["send", result()], ["call", "model", "setModel", "x"], ["exit", 0]]);
scene("more input and canUseTool", [start, ["stream-input", "input", user("x")], ["wait", 300], ["send", result()], ["exit", 0]], canUseTool);
scene("more input after close", [start, ["close"], ["stream-input", "input", user("x")], ["exit", 0]]);
scene("more input after the exit event", [start, ["exit-event", 0], ["stream-input", "input", user("x")], ["stdout-end"]]);

// Writing to a process that is going away.
scene("requests after the end of input", [start, ["call", "model", "setModel", "x"], ["exit", 0]], { prompt: { then: "end" } });
scene("requests after the exit event", [start, ["together", ["exit-event", 1], ["call", "one", "setModel", "x"]], ["call", "two", "setModel", "x"], ["stdout-end"]]);
scene("requests with an exit code but no event", [start, ["set", { exitCode: 1 }], ["call", "one", "setModel", "x"], ["set", { exitCode: null, killed: true }], ["call", "two", "setModel", "x"]]);
scene("the input breaks", [start, ["stdin-breaks"], ["call", "one", "setModel", "x"], ["wait", 3000], ["call", "two", "setModel", "x"], ["exit", 0]]);
scene("the input breaks under a message", [start, ["stdin-breaks"], ["push", user("x")], ["push", user("y")], ["exit", 0]]);
scene("the input breaks under a message, and the process fails", [start, ["stdin-breaks"], ["push", user("x")], ["push", user("y")], ["exit", 1]]);
scene("the input breaks, then an abort", [start, ["stdin-breaks"], ["call", "one", "setModel", "x"], ["abort"], ["exit", 0]]);

// Control methods.
const usage = "usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET";
const calls = [["interrupt"], ["setPermissionMode", "plan"], ["setMcpPermissionModeOverride", "s", null], ["setMcpPermissionModeOverride", "s", "auto"], ["setModel"], ["setModel", "x"], ["setMaxThinkingTokens", null], ["setMaxThinkingTokens", 5, "summarized"], ["setMaxThinkingTokens", 0], ["applyFlagSettings", { effortLevel: "low", x: null }], ["updateSettings", "localSettings", { a: 1 }], ["initializationResult"], ["reinitialize"], ["supportedCommands"], ["supportedModels"], ["supportedAgents"], ["accountInfo"], ["mcpServerStatus"], ["getContextUsage"], ["getContextUsage", { detail: "summary" }], [usage], [usage, { skipBehaviors: true }], [usage, { skipBehaviors: false }], ["readFile", "/p"], ["readFile", "/p", { maxBytes: 5, encoding: "base64" }], ["reloadPlugins"], ["reloadPlugins", { holdOnCacheImpact: true }], ["reloadPlugins", { holdOnCacheImpact: false }], ["reloadSkills"], ["reloadOutputStyles"], ["rewindFiles", "u"], ["rewindFiles", "u", { dryRun: true }], ["rewindFiles", "u", { dryRun: false }], ["seedReadState", "/p", 12.5], ["reconnectMcpServer", "s"], ["toggleMcpServer", "s", false], ["stopTask", "t"], ["backgroundTasks"], ["backgroundTasks", "tu"]];
const each = calls.map((c, i) => ["call", `${i} ${c[0]}`, ...c]);
scene("methods, answered in full", [start, ...each, ["set-servers", "servers", { s: { command: "c" } }]], one({ ok: { got: 1, still_queued: [{ uuid: "u" }], mcpServers: [1], models: [2], warning: "w", contents: "c", encoding: "utf-8", backgrounded: false, canRewind: true, tasks: 1 } }));
for (const ok of [{ still_queued: ["u", 1, "v"], cancelled: ["c", 2], more: 1 }, { still_queued: [] }, { still_queued: "u" }, { still_queued: null }, { cancelled: ["c"] }, { still_queued: ["u"], cancelled: "c" }]) scene(`an interrupt answered with ${JSON.stringify(ok)}`, [["call", "interrupt", "interrupt"]], one({ ok }));
scene("odd answers", [["call", "status", "mcpServerStatus"], ["call", "tasks", "backgroundTasks"], ["call", "file", "readFile", "/p"], ["call", "override", "setMcpPermissionModeOverride", "s", null]], one({ ok: { mcpServers: null, backgrounded: null } }));
scene("answers that are null", [["call", "status", "mcpServerStatus"], ["call", "tasks", "backgroundTasks"], ["call", "file", "readFile", "/p"], ["call", "override", "setMcpPermissionModeOverride", "s", null], ["call", "interrupt", "interrupt"], ["call", "usage", "getContextUsage"]], one({ ok: null }));
scene("methods, answered with nothing", [start, ...each, ["set-servers", "servers", {}]], one({ raw: { subtype: "success" } }));
scene("methods, answered with an empty object", [start, ...each, ["set-servers", "servers", {}]]);
scene("methods, refused", [start, ...each, ["set-servers", "servers", {}]], one({ fail: "bad thing" }));
scene("a refusal without a text", [start, ["call", "model", "setModel", "x"]], one({ raw: { subtype: "error" } }));
scene("an unknown kind of answer", [start, ["call", "model", "setModel", "x"], ["call", "status", "mcpServerStatus"]], one({ raw: { subtype: "odd", response: { mcpServers: [3] } } }));
scene("initialize is refused", [start, init, ["call", "commands", "supportedCommands"], ["call", "model", "setModel", "x"], ["call", "again", "reinitialize"], ["exit", 0]], { auto: { initialize: { fail: "no init" } } });
scene("initialize is refused, then not", [start, init, ["settle", "initialize", { ok: INIT }], init, ["together", ["call", "again", "reinitialize"], ["settle", "initialize", { ok: { commands: [], models: [], agents: [], account: {} } }]], init, ["call", "models", "supportedModels"]], mute);
scene("initialize is answered with nothing", [start, init, ["call", "commands", "supportedCommands"], ["call", "models", "supportedModels"], ["call", "agents", "supportedAgents"], ["call", "account", "accountInfo"]], { auto: { initialize: { raw: { subtype: "success" } } } });
scene("the answers come out of order", [start, ["call", "plan", "setPermissionMode", "plan"], ["call", "status", "mcpServerStatus"], ["settle", "mcp_status", { ok: { mcpServers: [1] } }], ["settle", "set_permission_mode", { ok: {} }], ["settle", "set_permission_mode", { fail: "twice" }]], { auto: { "*": null } });
scene("nothing answers for minutes", [start, init, ["call", "model", "setModel", "x"], ["wait", 20000]], mute);

// Permissions.
const full = { mcp_server: { name: "s", source: "sdk" }, permission_suggestions: [{ type: "addRules", rules: [{ toolName: "Bash", ruleContent: "ls:*" }, { toolName: "Read" }], behavior: "allow", destination: "localSettings" }, { type: "setMode", mode: "plan", destination: "session" }, { type: "addDirectories", directories: ["/a"], destination: "userSettings" }, { type: "addRules", rules: [], behavior: "ask", destination: "somewhere", future: [1] }], blocked_path: "/b", decision_reason: "dr", decision_reason_type: "rule", suppress_always_allow_rule: true, default_to_no: true, matched_ask_rule: { source: "s", tool_name: "t", rule_content: "r" }, title: "T", display_name: "DN", agent_id: "ag", description: "D", classifier_approvable: true, requires_user_interaction: true };
const decisions = [{ behavior: "allow", updatedInput: { b: 1 } }, { behavior: "allow" }, { behavior: "deny", message: "no", interrupt: true }, { behavior: "deny", message: "" }, null, { behavior: "allow", updatedInput: {}, updatedPermissions: [{ type: "addRules", rules: [{ toolName: "x" }], behavior: "allow", destination: "session" }], toolUseID: "mine", decisionClassification: "user_temporary" }];
scene("permission requests", [start, ["send", tool("full", "mcp__s__t", full)], ...decisions.slice(1).map((_, i) => ["send", tool(`r${i}`)]), ["send", tool("fails")], ["send", tool("fails silently", "X", { matched_ask_rule: { source: "s", tool_name: "t" } })]], { ...canUseTool, answers: { canUseTool: [...decisions.map((value) => ({ value })), { throw: "callback failed" }, { throw: "" }] } });
scene("requests without callbacks", [start, ["send", tool("x")], ["send", ask("y", { subtype: "nonsense" })], ["send", hook("z", "hook_9", {})], ["send", ask("d", { subtype: "request_user_dialog", dialog_kind: "k", payload: {} })], ["send", ask("e", { subtype: "elicitation", mcp_server_name: "k", message: "m" })], ["send", mcp("m1", { id: 1, method: "x" })], ["send", mcp("m2", { method: "x" })], ["send", { type: "control_request", request_id: "none" }]]);
const abortable = { options: { canUseTool: F, hooks: { Stop: [{ hooks: [F] }] } }, answers: { canUseTool: [{ until: "abort", throw: "aborted!" }, { until: "abort", value: { behavior: "deny", message: "late" } }, { until: "abort", value: { behavior: "deny", message: "later" } }], hook_0: [{ until: "abort", value: {} }] } };
scene("cancelled callbacks", [start, ["send", tool("r1", "A")], ["send", tool("r2", "B")], ["send", hook("h1", "hook_0", { hook_event_name: "Stop" }, { tool_use_id: "tt" })], ["send", cancel("r1")], ["send", cancel("r2")], ["send", cancel("h1")], ["send", cancel("h1")], ["send", tool("r1", "C")]], abortable);
scene("a request twice", [start, ["send", tool("r1", "A"), tool("r1", "B")], ["go"], ["send", tool("r1", "C")]], { ...canUseTool, answers: { canUseTool: [{ until: "go", value: { behavior: "allow" } }, { value: { behavior: "deny", message: "C" } }] } });
for (const [name, op] of Object.entries({ close: ["close"], exit: ["exit", 0], abort: ["abort"] })) {
  scene(`callbacks pending at ${name}`, [start, ["send", tool("r1", "A")], op, ["exit", 0]], abortable);
  scene(`a callback settles after ${name}`, [start, ["send", tool("r1", "A")], op, ["go"], ["exit", 0]], { ...canUseTool, answers: { canUseTool: [{ until: "go", value: { behavior: "allow" } }] } });
}
scene("requests waiting at initialize", [start, ["wait", 100], ["call", "again", "reinitialize"], ["wait", 100], ["call", "once more", "reinitialize"], ["wait", 100]], { options: { canUseTool: F, onUserDialog: F }, answers: { canUseTool: [{ until: "go", value: { behavior: "allow" } }], onUserDialog: Array(3).fill({ value: { behavior: "cancelled" } }) }, auto: { initialize: { ok: INIT, beside: { pending_permission_requests: [tool("p1", "A")], pending_user_dialog_requests: [ask("p2", { subtype: "request_user_dialog", dialog_kind: "k", payload: {} })] } } } });

// Hooks, dialogs, elicitation.
const outputs = [{}, { continue: false, stopReason: "x" }, { async: true, asyncTimeout: 5 }, null, { hookSpecificOutput: { hookEventName: "UserPromptSubmit", additionalContext: "é" } }];
scene("hooks", [start, ...outputs.map((_, i) => ["send", hook(`h${i}`, "hook_0", { hook_event_name: "UserPromptSubmit", prompt: "p" })]), ["send", hook("b", "hook_1", {}, { tool_use_id: "t" })], ["send", hook("c", "hook_2", { a: 1 })]], { options: { hooks: { UserPromptSubmit: [{ hooks: [F, F] }], Stop: [{ matcher: "x", timeout: 5, hooks: [F] }] } }, answers: { hook_0: outputs.map((value) => ({ value })), hook_1: [{ throw: "hook boom" }] } });
const dialog = (id, more = {}) => ask(id, { subtype: "request_user_dialog", dialog_kind: "k", payload: { p: 1 }, ...more });
scene("dialogs", [start, ["send", dialog("d0", { tool_use_id: "tu" })], ["send", dialog("d1")], ["send", dialog("d2")], ["send", dialog("d3")]], { options: { onUserDialog: F, supportedDialogKinds: ["k"] }, answers: { onUserDialog: [{ value: { behavior: "completed", result: { a: 1 } } }, { value: { behavior: "cancelled" } }, { value: null }, { throw: "dialog failed" }] } });
const elicit = (id, more = {}) => ask(id, { subtype: "elicitation", mcp_server_name: "s", message: "m", ...more });
scene("elicitation", [start, ["send", elicit("e0", { mode: "form", url: "u", elicitation_id: "ei", requested_schema: { a: 1 }, title: "t", display_name: "dn", description: "de" })], ["send", elicit("e1")], ["send", elicit("e2")]], { options: { onElicitation: F }, answers: { onElicitation: [{ value: { action: "accept", content: { x: 1 } } }, { value: { action: "cancel" } }, { throw: "elicitation failed" }] } });

// SDK MCP servers, at their transport.
scene("an MCP server", [start,
  ["send", mcp("m1", { id: 0, method: "initialize", params: { a: "é" } })], ["mcp-send", "k", { jsonrpc: "2.0", id: 0, result: { ok: 1 } }],
  ["send", mcp("m2", { method: "notifications/initialized" })],
  ["mcp-send", "k", { jsonrpc: "2.0", method: "notifications/tools/list_changed" }],
  ["mcp-send", "k", { jsonrpc: "2.0", id: 0, method: "roots/list" }], ["send", mcp("m3", { id: 0, result: { roots: [] } })],
  ["send", mcp("m4", { id: "1", method: "a" }), mcp("m5", { id: 1, method: "b" })], ["mcp-send", "k", { jsonrpc: "2.0", id: 1, result: { a: 1 } }], ["mcp-send", "k", { jsonrpc: "2.0", id: "1", result: { a: 2 } }],
  ["send", mcp("m6", { id: 2, method: "c" })], ["mcp-send", "k", { jsonrpc: "2.0", id: 2, method: "same/id" }], ["mcp-send", "k", { jsonrpc: "2.0", id: 2, error: { code: 1, message: "e" } }],
  ["send", mcp("m7", { id: null, method: "ping" })], ["send", mcp("m8", { foo: 1 })], ["send", mcp("m9", { id: 1 }, "zz")], ["send", ask("m10", { subtype: "mcp_message", server_name: "k" })],
  ["send", mcp("m11", { id: 3, method: "slow" })], ["send", cancel("m11")], ["mcp-send", "k", { jsonrpc: "2.0", id: 3, result: {} }],
  ["send", mcp("m12", { id: 4, method: "slow" })], ["close"], ["mcp-send", "k", { jsonrpc: "2.0", id: 4, result: {} }]], k);
scene("an MCP server at the exit", [start, ["send", mcp("m1", { id: 1, method: "slow" })], ["exit", 0], ["mcp-send", "k", { jsonrpc: "2.0", id: 1, result: {} }]], k);
scene("an MCP server at an abort", [start, ["send", mcp("m1", { id: 1, method: "slow" })], ["abort"], ["mcp-send", "k", { jsonrpc: "2.0", id: 1, result: {} }], ["mcp-send", "k", { jsonrpc: "2.0", method: "n" }], ["exit", 0]], k);
scene("an MCP server closes its transport", [start, ["mcp-close", "k"], ["mcp-close", "k"], ["send", mcp("m1", { id: 1, method: "ping" })], ["mcp-send", "k", { jsonrpc: "2.0", id: 1, result: {} }], ["call", "again", "reinitialize"], ["close"]], k);
scene("an MCP server fails to connect", [start, init, ["send", mcp("m1", { id: 1, method: "ping" })], ["call", "again", "reinitialize"], ["close"]], { ...k, connect: { k: "fails" } });
scene("an MCP server hangs connecting", [start, init, ["call", "model", "setModel", "x"], ["send", mcp("m1", { id: 1, method: "ping" })], ["close"]], { ...k, connect: { k: "hangs" } });
const sdkServer = (instance, more = {}) => ({ type: "sdk", name: instance, instance, ...more });
scene("other MCP servers", [start, ["set-servers", "one", { b: sdkServer("b", { timeout: 5 }), c: { command: "x" }, a: sdkServer("a2") }], ["set-servers", "two", { b: sdkServer("b2") }], ["send", mcp("m1", { id: 1, method: "ping" }, "a"), mcp("m2", { id: 1, method: "ping" }, "b")], ["call", "again", "reinitialize"], ["set-servers", "three", {}], ["send", mcp("m3", { id: 1, method: "ping" }, "b")], ["set-servers", "four", { b: sdkServer("b3"), d: sdkServer("d") }], ["call", "again", "reinitialize"], ["close"], ["set-servers", "five", { e: sdkServer("e") }]], { options: { mcpServers: { a: sdkServer("a") } }, connect: { d: "fails" }, ...one({ ok: { added: ["b"], removed: [], errors: {} } }) });
scene("other MCP servers after an abort", [start, ["abort"], ["set-servers", "one", { b: sdkServer("b") }], ["exit", 0]]);

const wanted = process.argv[2];
const played = scenes.filter((s) => !wanted || s.name.includes(wanted));
process.on("unhandledRejection", (e) => console.log("unhandled:", text(e)));
const logs = await Promise.all(played.map(play));
if (wanted) for (const [i, s] of played.entries()) console.log(`## ${s.name}\n${Object.entries(logs[i]).map(([c, l]) => `${c}\n${l.map((x) => "  " + JSON.stringify(x)).join("\n")}`).join("\n")}`);
else writeGolden("query", { init: INIT, scenes: played.map((s, i) => ({ ...s, log: logs[i] })) });
process.exit(0);
