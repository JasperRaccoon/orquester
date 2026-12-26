// What a `Server` and a `Client` send, answer and tell, message by message: programs over a bare transport on a mocked clock.
import { mock } from "node:test";
import { golden, sdk } from "./lib.mjs";
import { makeServer } from "./tools.mjs";
const { Client } = await sdk("client/index.js");
const T = await sdk("types.js");

mock.timers.enable({ apis: ["setTimeout", "Date"] });
const settle = async () => { for (let i = 0; i < 12; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const error = (e) => ({ name: e.name, message: e.message, ...(e.code !== undefined && e.name !== "AbortError" && { code: e.code }), ...(e.data !== undefined && { data: e.data }) });

async function run({ side, options = {}, steps }) {
  const log = [];
  const note = (...entry) => log.push(JSON.parse(JSON.stringify(entry)));
  const transport = {
    async start() { note("start"); },
    async send(message, o) {
      note("send", message, ...(o?.relatedRequestId !== undefined ? [{ related: o.relatedRequestId }] : []));
      if (options.sendFails) throw new Error("pipe broke");
    },
    async close() { note("transport closed"); this.onclose?.(); },
    setProtocolVersion(v) { note("version", v); }
  };
  if (options.sessionId) transport.sessionId = options.sessionId;
  let client, server;
  if (side === "server") {
    server = makeServer((t) => note("note", t)).server;
  } else {
    const changed = (name) => ({ ...options.listChanged?.[name], onChanged: (e, items) => note("changed", name, e ? error(e) : null, items) });
    const listChanged = Object.fromEntries(Object.keys(options.listChanged ?? {}).map((name) => [name, changed(name)]));
    client = new Client({ name: "raw", version: "0" }, { ...(options.capabilities && { capabilities: options.capabilities }), enforceStrictCapabilities: options.strict, debouncedNotificationMethods: options.debounced, listChanged });
    client.onerror = (e) => note("onerror", e.message);
    client.onclose = () => note("onclose");
  }
  const aborts = {};
  const track = (id, promise) => void promise.then((v) => note("result", id, v ?? null), (e) => note("error", id, e instanceof Error ? error(e) : { thrown: e }));
  const requestOptions = (id, o = {}) => {
    if (o.signal) aborts[id] = new AbortController();
    if (o.aborted) aborts[id].abort("before");
    return { ...o, signal: aborts[id]?.signal, ...(o.onprogress && { onprogress: (p) => note("progress", id, p) }) };
  };
  for (const { op, id, ...s } of steps) {
    const peer = client ?? server.server;
    if (op === "connect") track(id ?? "connect", (client ?? server).connect(transport));
    else if (op === "recv") transport.onmessage?.(s.message, s.extra);
    else if (op === "request") track(id, peer.request(s.request, s.schema ? T[s.schema] : T.ResultSchema, requestOptions(id, s.options)));
    else if (op === "notify") track(id, peer.notification(s.notification, s.options));
    else if (op === "listTools") track(id, client.listTools(s.params));
    else if (op === "callTool") track(id, client.callTool(s.params, undefined, requestOptions(id, s.options)));
    else if (op === "ping") track(id, client.ping());
    else if (op === "setLevel") track(id, client.setLoggingLevel(s.level));
    else if (op === "rootsChanged") track(id, client.sendRootsListChanged());
    else if (op === "info") note("info", client.getServerCapabilities() ?? null, client.getServerVersion() ?? null, client.getInstructions() ?? null);
    else if (op === "onRoots") {
      try { client.setRequestHandler(T.ListRootsRequestSchema, async () => ({ roots: [{ uri: "file:///r" }] })); note("set"); } catch (e) { note("refused", error(e)); }
    }
    else if (op === "register") {
      try { client.registerCapabilities(s.capabilities); note("registered"); } catch (e) { note("refused", error(e)); }
    }
    else if (op === "abort") aborts[id].abort(s.reason);
    else if (op === "advance") { for (let left = s.ms; left > 0; left -= 50) mock.timers.tick(Math.min(50, left)); }
    else if (op === "close") track("close", peer.close());
    else throw new Error(op);
    await settle();
  }
  return [...log];
}

const rpc = (id, method, params) => ({ op: "recv", message: { jsonrpc: "2.0", id, method, ...(params && { params }) } });
const note = (method, params) => ({ op: "recv", message: { jsonrpc: "2.0", method, ...(params && { params }) } });
const answer = (id, result) => ({ op: "recv", message: { jsonrpc: "2.0", id, result } });
const fail = (id, error) => ({ op: "recv", message: { jsonrpc: "2.0", id, error } });
const call = (id, name, args, more) => rpc(id, "tools/call", { name, ...(args && { arguments: args }), ...more });
const init = (version = "2025-06-18", capabilities = {}) => rpc(0, "initialize", { protocolVersion: version, capabilities, clientInfo: { name: "c", version: "9" } });
const connect = { op: "connect" };
const ready = [connect, init(), note("notifications/initialized")];

const servers = {
  "tools are listed": [...ready, rpc(1, "tools/list"), rpc("two", "tools/list", {}), rpc(3, "tools/list", { cursor: "x" })],
  "each version": T.SUPPORTED_PROTOCOL_VERSIONS.concat("1999-01-01", "").map((v) => init(v)).toSpliced(0, 0, connect),
  "initialize that is none": [connect, rpc(1, "initialize"), rpc(2, "initialize", { protocolVersion: 5 }), rpc(3, "initialize", { protocolVersion: "x", capabilities: {}, clientInfo: { name: "n" } })],
  "ping, and what there is none of": [connect, rpc(1, "ping"), rpc(2, "nope/x"), rpc(3, "prompts/list"), rpc(4, "completion/complete", {}), note("nope"), rpc(5, "resources/list", { cursor: "c" }), rpc(6, "resources/list"), rpc(7, "tasks/list")],
  "arguments": [...ready,
    call(1, "echo", { text: "hi", kind: "b", count: 3, list: [{ id: "1", at: null }], map: { z: true, "1": false }, 2: "two", extra: 1 }),
    call(2, "echo", {}), call(3, "echo"), call(4, "echo", { text: "", count: 9.5, kind: "q", list: [{ id: 1, at: true, more: 0 }] }),
    call(5, "strict", { path: "p", other: 1, "a b": 2 }), call(6, "strict", { path: "p" }), call(7, "union", { op: "x", n: 1 }), call(8, "union", { op: "z" }), call(9, "union"),
    call(10, "noargs", { a: 1 }), call(11, "noargs", undefined, { _meta: { progressToken: "t", "k/v": [1] } }), call(12, "empty", { a: 1 }), call(13, "empty"), call(14, "nope", {}),
    rpc(15, "tools/call"), rpc(16, "tools/call", { name: 5 }), rpc(17, "tools/call", { name: "echo", arguments: [] }), call(18, "echo", { text: "😀 \u0000 \ud7ff" })],
  "results": [...ready, ...["good", "bad", "missing", "error"].map((mode, i) => call(i + 1, "output", { mode })), call(9, "content"),
    ...["mcp", "url", "zod", "malformed", "nothing", "other"].map((how, i) => call(i + 10, "throws", { how }))],
  "cancelled": [...ready, call(1, "wait"), note("notifications/cancelled", { requestId: 1, reason: "enough" }), call("s", "wait"), note("notifications/cancelled", { requestId: "s" }), note("notifications/cancelled", { requestId: 99 }), note("notifications/cancelled", {}), call(3, "wait"), { op: "close" }, call(4, "wait")],
  "progress goes with its request": [...ready, call(1, "progress", { steps: 3 }, { _meta: { progressToken: 5 } })],
  "asks the client": [connect, init("2025-11-25", { roots: {} }), call(1, "ask"), answer(0, { roots: [{ uri: "file:///a", name: "A" }] }), call(2, "ask"), fail(1, { code: -32601, message: "Method not found", data: [1] }), call(3, "ask"), answer(2, { roots: 5 }), call(4, "ask"), note("notifications/cancelled", { requestId: 4 }), call(5, "ask"), { op: "advance", ms: 60000 }],
  "logging": [...ready, call(1, "log", { level: "debug" }), rpc(2, "logging/setLevel", { level: "error" }), call(3, "log", { level: "warning" }), call(4, "log", { level: "critical" }), rpc(5, "logging/setLevel", { level: "loud" })],
  "tools that change": [...ready, ...["disable", "rename", "schema", "remove", "add"].flatMap((what, i) => [call(i + 1, "change", { what })]), rpc(10, "tools/list"), call(11, "echo", { text: "x" }), call(12, "noargs"), call(13, "renamed"), call(14, "strict", { path: "", q: 1 }), call(15, "empty"), call(16, "added"), call(17, "change", { what: "enable" }), call(18, "echo", { text: "x" }), call(19, "change", { what: "again" })],
  "messages that are none": [...ready, { op: "recv", message: { jsonrpc: "2.0", id: 5, result: {} } }, { op: "recv", message: { hello: 1 } }, note("notifications/progress", { progressToken: 9, progress: 1 }), note("notifications/progress", { progress: 1 })],
  "server's own requests": [connect, init("2025-11-25", { roots: { listChanged: true } }),
    { op: "request", id: "a", request: { method: "roots/list" }, schema: "ListRootsResultSchema" }, answer(0, { roots: [] }),
    { op: "notify", id: "n", notification: { method: "notifications/tools/list_changed" } }, { op: "notify", id: "p", notification: { method: "notifications/prompts/list_changed" } }, { op: "notify", id: "x", notification: { method: "notifications/whatever", params: { a: 1 } } }],
  "twice": [connect, { op: "connect", id: "again" }],
  "closed": [connect, { op: "close" }, { op: "close" }, { op: "request", id: "a", request: { method: "ping" } }, { op: "notify", id: "n", notification: { method: "notifications/x" } }]
};
const welcome = (capabilities = {}, more) => answer(0, { protocolVersion: "2025-06-18", capabilities, serverInfo: { name: "s", version: "1" }, ...more });
const up = (capabilities, more) => [{ op: "connect" }, welcome(capabilities, more)];
const tool = (name, more) => ({ name, inputSchema: { type: "object" }, ...more });
const clients = {
  "initialize": { steps: [...up({ tools: { listChanged: true }, custom: { a: 1 } }, { instructions: "do", _meta: { q: 1 }, extra: 2 }), { op: "info" }, { op: "register", capabilities: {} }, { op: "ping", id: "p" }, answer(1, {}), { op: "close" }, { op: "ping", id: "q" }] },
  "capabilities": { options: { capabilities: { roots: { listChanged: true }, sampling: {} } }, steps: [{ op: "register", capabilities: { roots: { more: 1 }, tasks: {}, experimental: { x: {} } } }, { op: "onRoots" }, ...up(), rpc(7, "roots/list"), rpc(8, "sampling/createMessage", {}), rpc(9, "ping"), { op: "rootsChanged", id: "r" }] },
  "no roots": { steps: [{ op: "onRoots" }, ...up(), { op: "rootsChanged", id: "r" }] },
  "a version there is none of": { steps: [{ op: "connect" }, answer(0, { protocolVersion: "1.0", capabilities: {}, serverInfo: { name: "s", version: "1" } }), { op: "info" }] },
  "initialize fails": { steps: [{ op: "connect" }, fail(0, { code: -32000, message: "no" }), { op: "info" }] },
  "initialize is answered with something else": { steps: [{ op: "connect" }, answer(0, { protocolVersion: 5 })] },
  "nobody answers": { steps: [{ op: "connect" }, { op: "advance", ms: 60000 }] },
  "closed while it waits": { steps: [{ op: "connect" }, { op: "close" }] },
  "a session to go on with": { options: { sessionId: "abc" }, steps: [{ op: "connect" }, { op: "info" }, { op: "listTools", id: "l" }, answer(0, { tools: [] })] },
  "the transport fails": { options: { sendFails: true }, steps: [{ op: "connect" }] },
  "tools": { steps: [...up({ tools: {} }),
    { op: "listTools", id: "l", params: { cursor: "c" } }, answer(1, { tools: [tool("a", { outputSchema: { type: "object" } }), tool("t", { execution: { taskSupport: "required" } }), tool("o", { execution: { taskSupport: "optional" }, title: "O", unknown: 1 })], nextCursor: "n" }),
    { op: "callTool", id: "a", params: { name: "a", arguments: { x: 1 } } }, answer(2, { content: [] }),
    { op: "callTool", id: "a2", params: { name: "a" } }, answer(3, { content: [{ type: "text", text: "no" }], isError: true }),
    { op: "callTool", id: "a3", params: { name: "a" } }, answer(4, { structuredContent: { any: 1 } }),
    { op: "callTool", id: "t", params: { name: "t" } }, { op: "callTool", id: "o", params: { name: "o", _meta: { "x/y": 1 } } }, answer(5, { content: [{ type: "nope" }] }),
    { op: "callTool", id: "e", params: { name: "o" } }, fail(6, { code: -32602, message: "bad", data: { why: ["é"] } }),
    { op: "callTool", id: "u", params: { name: "o" } }, fail(7, { code: -32042, message: "sign in", data: { elicitations: [{ mode: "url", message: "m", url: "https://e.x/", elicitationId: "1" }] } }),
    { op: "listTools", id: "bad" }, answer(8, { tools: [{ name: "no schema" }] })] },
  "strict": { options: { strict: true }, steps: [...up({ resources: {}, logging: {} }), { op: "listTools", id: "l" }, { op: "callTool", id: "c", params: { name: "x" } }, { op: "setLevel", id: "s", level: "info" }, answer(1, {}),
    ...["prompts/get", "prompts/list", "resources/list", "resources/templates/list", "resources/read", "resources/subscribe", "resources/unsubscribe", "completion/complete", "own/thing"].map((method) => ({ op: "request", id: method, request: { method } }))] },
  "options of a request": { steps: [...up({ tools: {} }),
    { op: "callTool", id: "p", params: { name: "x", _meta: { mine: 1 } }, options: { onprogress: true, timeout: 1000, resetTimeoutOnProgress: true } }, { op: "advance", ms: 900 }, note("notifications/progress", { progressToken: 1, progress: 1, total: 3 }), { op: "advance", ms: 900 }, note("notifications/progress", { progressToken: 1, progress: 2, message: "m", more: 1 }), answer(1, { content: [] }), note("notifications/progress", { progressToken: 1, progress: 3 }),
    { op: "callTool", id: "t", params: { name: "x" }, options: { timeout: 1000 } }, { op: "advance", ms: 950 }, { op: "advance", ms: 50 }, answer(2, { content: [] }),
    { op: "callTool", id: "m", params: { name: "x" }, options: { onprogress: true, timeout: 1000, resetTimeoutOnProgress: true, maxTotalTimeout: 1500 } }, { op: "advance", ms: 900 }, note("notifications/progress", { progressToken: 3, progress: 1 }), { op: "advance", ms: 700 }, note("notifications/progress", { progressToken: 3, progress: 2 }),
    { op: "callTool", id: "a", params: { name: "x" }, options: { signal: true } }, { op: "abort", id: "a", reason: "changed my mind" }, answer(4, { content: [] }),
    { op: "callTool", id: "b", params: { name: "x" }, options: { signal: true } }, { op: "abort", id: "b" },
    { op: "callTool", id: "c", params: { name: "x" }, options: { signal: true, aborted: true } }, { op: "advance", ms: 300 }] },
  "answers that fit nothing": { steps: [...up(), answer(9, {}), fail("z", { code: 1, message: "m" }), { op: "recv", message: { jsonrpc: "2.0", error: { code: -32700, message: "Parse error" } } }, note("notifications/cancelled", { requestId: 1, reason: "x" }), { op: "ping", id: "p" }, answer("1", {})] },
  "lists that change": { options: { listChanged: { tools: {}, prompts: { debounceMs: 0 }, resources: { autoRefresh: false, debounceMs: 100 } } }, steps: [...up({ tools: { listChanged: true }, prompts: { listChanged: true }, resources: { listChanged: true } }),
    note("notifications/tools/list_changed"), { op: "advance", ms: 200 }, note("notifications/tools/list_changed"), { op: "advance", ms: 250 }, { op: "advance", ms: 50 }, answer(1, { tools: [tool("n")] }),
    note("notifications/prompts/list_changed"), answer(2, { prompts: [{ name: "p" }] }), note("notifications/prompts/list_changed"), fail(3, { code: -1, message: "gone" }),
    note("notifications/resources/list_changed"), note("notifications/resources/list_changed"), { op: "advance", ms: 100 }] },
  "lists the server does not speak of": { options: { listChanged: { tools: {}, prompts: {} } }, steps: [...up({ tools: {} }), note("notifications/tools/list_changed"), { op: "advance", ms: 300 }] },
  "list options that are none": { options: { listChanged: { tools: { debounceMs: -5 } } }, steps: up({ tools: { listChanged: true } }) },
  "notifications of a turn": { options: { debounced: ["notifications/x"] }, steps: [...up(), { op: "notify", id: "1", notification: { method: "notifications/x" } }, { op: "notify", id: "2", notification: { method: "notifications/x", params: { a: 1 } } }] }
};
const all = [];
for (const [name, steps] of Object.entries(servers)) all.push({ side: "server", name, steps });
for (const [name, program] of Object.entries(clients)) all.push({ side: "client", name, ...program });
for (const program of all) program.log = await run(program);
golden("transcripts", all);
