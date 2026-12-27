// What the server transport answers over HTTP, byte for byte but for the date: raw requests on raw sockets, against `node:http`.
import http from "node:http";
import net from "node:net";
import { golden, sdk } from "./lib.mjs";
import { makeServer } from "./tools.mjs";
const { StreamableHTTPServerTransport } = await sdk("server/streamableHttp.js");

/** Its streams have names of their own: s1, s2, … */
class Store {
  events = [];
  names = new Map();
  constructor(kind) {
    this.kind = kind;
    if (kind !== "blind") this.getStreamIdForEventId = async (id) => { if (kind === "failing") throw new Error("disk gone"); return this.events.find((e) => e.id === id)?.stream; };
  }
  async storeEvent(stream, message) {
    if (this.kind === "full") throw new TypeError("no space");
    if (!this.names.has(stream)) this.names.set(stream, `s${this.names.size + 1}`);
    const id = `${this.names.get(stream)}-e${this.events.length + 1}`;
    this.events.push({ id, stream, message });
    return id;
  }
  async replayEventsAfter(last, { send }) {
    const at = this.events.findIndex((e) => e.id === last);
    const { stream } = this.events[at] ?? { stream: "nowhere" };
    for (const e of this.events.slice(at + 1)) if (e.stream === stream && Object.keys(e.message).length > 0) await send(e.id, e.message);
    return stream;
  }
}
/** `{ head, body, ended }` of what came so far, or nothing before the head is there. */
function response(bytes) {
  const at = bytes.indexOf("\r\n\r\n");
  if (at < 0) return undefined;
  const head = bytes.subarray(0, at).toString("latin1").replace(/\r\nDate: [^\r]*/i, "\r\nDate: *");
  let rest = bytes.subarray(at + 4);
  const length = /\r\ncontent-length: (\d+)/i.exec(head);
  if (length) return { head, body: rest.toString(), ended: rest.length >= Number(length[1]) };
  if (!/\r\ntransfer-encoding: chunked/i.test(head)) return { head, body: rest.toString(), ended: true };
  let body = "";
  for (;;) {
    const line = rest.indexOf("\r\n");
    const size = line < 0 ? NaN : parseInt(rest.subarray(0, line).toString(), 16);
    if (size === 0) return { head, body, ended: true };
    if (Number.isNaN(size) || rest.length < line + 2 + size + 2) return { head, body, ended: false };
    body += rest.subarray(line + 2, line + 2 + size).toString();
    rest = rest.subarray(line + 2 + size + 2);
  }
}
async function run({ options = {}, steps }) {
  const errors = [];
  const store = options.store && new Store(options.store);
  let sessions = 0, server, transport;
  const make = async () => {
    const { store: _, fresh, parsed, sessions: has, initFails, auth, ...rest } = options;
    ({ server } = makeServer((text) => { if (options.notes) errors.push(text); }));
    transport = new StreamableHTTPServerTransport({
      ...rest,
      sessionIdGenerator: has ? () => `session-${sessions += 1}` : undefined,
      ...(has && { onsessioninitialized: async (id) => { errors.push(`began ${id}`); if (initFails) throw new Error("refused"); }, onsessionclosed: (id) => { errors.push(`ended ${id}`); } }),
      ...(store && { eventStore: store })
    });
    await server.connect(transport);
    const onerror = transport.onerror;
    transport.onerror = (e) => { errors.push(`transport: ${e.name}: ${e.message}`); onerror?.(e); };
  };
  await make();
  const front = http.createServer(async (req, res) => {
    if (options.fresh) await make();
    let body;
    if (options.parsed && req.method === "POST") {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      body = JSON.parse(Buffer.concat(chunks).toString());
    }
    if (options.auth) req.auth = options.auth;
    await transport.handleRequest(req, res, body);
  });
  await new Promise((resolve) => front.listen(0, "127.0.0.1", resolve));
  const { port } = front.address();
  const conns = [];
  for (const s of steps) {
    if (s.op === "server") {
      if (s.do === "log") await server.sendLoggingMessage({ level: "info", data: s.data });
      if (s.do === "closeStandalone") transport.closeStandaloneSSEStream();
      if (s.do === "closeStream") transport.closeSSEStream(s.id);
      if (s.do === "close") await transport.close();
    } else if (s.op === "drop") {
      const gone = new Promise((resolve) => conns[s.of].res.once("close", resolve));
      conns[s.of].socket.destroy();
      await gone;
    } else if (s.op === "send") {
      let c = conns[s.on];
      if (!c) {
        c = { socket: net.connect(port, "127.0.0.1"), done: [], bytes: Buffer.alloc(0), wake: () => {} };
        conns.push(c);
        c.socket.on("data", (d) => { c.bytes = Buffer.concat([c.bytes, d]); c.wake(); }).on("error", () => {}).on("close", () => { c.closed = true; c.wake(); });
        front.once("request", (_req, res) => { c.res = res; });
      } else {
        c.done.push(c.bytes);
        c.bytes = Buffer.alloc(0);
      }
      const body = s.body === undefined ? undefined : typeof s.body === "string" ? s.body : JSON.stringify(s.body);
      const lines = [`${s.method ?? "POST"} ${s.path ?? "/mcp"} HTTP/1.1`, ...s.headers, ...(body === undefined ? [] : [`Content-Length: ${Buffer.byteLength(body)}`])];
      c.socket.write(`${lines.join("\r\n")}\r\n\r\n${body ?? ""}`);
      c.until = s.until;
    }
    const target = s.op === "send" ? conns[s.on ?? conns.length - 1] : conns[s.wait];
    const until = s.op === "send" ? s.until : s.until;
    while (target) {
      const r = response(target.bytes);
      if (r && (until === undefined ? r.ended : until === "" || r.body.includes(until))) break;
      if (target.closed) break;
      await new Promise((resolve) => { target.wake = resolve; });
    }
  }
  const log = conns.map((c) => [...c.done, c.bytes].map((b) => response(b) ?? { nothing: b.toString() }));
  for (const c of conns) c.socket.destroy();
  front.closeAllConnections();
  await new Promise((resolve) => front.close(resolve));
  return { responses: log, errors };
}

const H = { host: "Host: 127.0.0.1", accept: "Accept: application/json, text/event-stream", type: "Content-Type: application/json" };
const all = [H.host, H.accept, H.type];
const send = (body, headers = all, more) => ({ op: "send", headers, body, ...more });
const rpc = (id, method, params) => ({ jsonrpc: "2.0", ...(id !== null && { id }), method, ...(params && { params }) });
const call = (id, name, args) => rpc(id, "tools/call", { name, arguments: args ?? {} });
const init = (id = 0, protocolVersion = "2025-06-18") => rpc(id, "initialize", { protocolVersion, capabilities: {}, clientInfo: { name: "c", version: "9" } });
const session = "Mcp-Session-Id: session-1";
const get = (headers, until = "", more) => ({ op: "send", method: "GET", headers: [H.host, "Accept: text/event-stream", ...headers], until, ...more });
const server = (what, more) => ({ op: "server", do: what, ...more });
const stateless = { fresh: true, enableJsonResponse: true };
const programs = {
  "the daemon's way": { options: { ...stateless, parsed: true }, steps: [
    send(init()), send(rpc(1, "tools/list")), send(call("é", "echo", { text: "😀 ü" })), send(rpc(null, "notifications/initialized")), send({ jsonrpc: "2.0", id: 1, result: {} }),
    send([rpc(1, "ping"), rpc(null, "notifications/x"), rpc("1", "ping"), call(2, "echo", {})]), send([rpc(3, "ping")]), send([]), send({}), send("null"), send("5"), send(rpc(1, "nope")), send(call(1, "echo", { text: "x".repeat(70000) }))] },
  "read by the transport": { options: stateless, steps: [
    send(rpc(1, "ping")), send("{"), send(""), send("\ufeff{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}"), send(undefined, [...all, "Content-Length: 0"]), send(call(1, "echo", { text: "y".repeat(20000) }))] },
  "headers it wants": { options: stateless, steps: [
    send(rpc(1, "ping"), [H.host, H.type]), send(rpc(1, "ping"), [H.host, H.type, "Accept: application/json"]), send(rpc(1, "ping"), [H.host, H.type, "Accept: */*"]), send(rpc(1, "ping"), [H.host, H.type, "Accept: text/event-stream", "Accept: application/json"]),
    send(rpc(1, "ping"), [H.host, H.accept]), send(rpc(1, "ping"), [H.host, H.accept, "Content-Type: text/plain"]), send(rpc(1, "ping"), [H.host, H.accept, "Content-Type: application/json; charset=utf-8"]),
    send(rpc(1, "ping"), [...all, "MCP-Protocol-Version: 2024-10-07"]), send(rpc(1, "ping"), [...all, "MCP-Protocol-Version: 1.0"]), send(init(), [...all, "MCP-Protocol-Version: 1.0"]), send(rpc(1, "ping"), [...all, "MCP-Protocol-Version: "])] },
  "methods": { options: stateless, steps: [...["PUT", "OPTIONS", "PATCH", "TRACE"].map((method) => send(undefined, all, { method })), send(undefined, all, { method: "DELETE" }), send(undefined, [H.host], { method: "GET" }), get([]), { op: "send", method: "HEAD", headers: all, until: "" }] },
  "hosts": { options: stateless, steps: [
    ...["", "a b", "evil.com/x", "u@h", "h:99999", "EXAMPLE.com", "example.com:80", "example.com:8080", "[::1]:3000", "ex%41mple.com", "a.b:"].map((h) => send(rpc(1, "ping"), [`Host: ${h}`, H.accept, H.type])),
    send(rpc(1, "ping"), all, { path: "http://other.example/x?y=1" }), send(rpc(1, "ping"), all, { path: "http://[bad" }), send(rpc(1, "ping"), all, { path: "/a%20b?c=ü" })] },
  "one connection": { options: stateless, steps: [send(rpc(1, "ping")), send(rpc(2, "ping"), [H.host, H.accept, "Content-Type: text/x"], { on: 0 }), send(rpc(3, "ping"), all, { on: 0 }), send(rpc(null, "notifications/x"), all, { on: 0 }), send(rpc(4, "ping"), [...all, "Connection: close"], { on: 0 })] },
  "a stateless one used twice": { options: { enableJsonResponse: true }, steps: [send(rpc(1, "ping")), send(rpc(2, "ping"))] },
  "rebinding": { options: { ...stateless, enableDnsRebindingProtection: true, allowedHosts: ["127.0.0.1:4000", "localhost:4000"], allowedOrigins: ["http://localhost:4000"] }, steps: [
    send(rpc(1, "ping")), send(rpc(1, "ping"), ["Host: localhost:4000", H.accept, H.type]), send(rpc(1, "ping"), ["Host: LOCALHOST:4000", H.accept, H.type]), send(rpc(1, "ping"), ["Host: localhost:4000", "Origin: http://evil", H.accept, H.type]), send(rpc(1, "ping"), ["Host: localhost:4000", "Origin: http://localhost:4000", H.accept, H.type]), send(undefined, ["Host: evil"], { method: "PUT" })] },
  "rebinding, with no lists": { options: { ...stateless, enableDnsRebindingProtection: true }, steps: [send(rpc(1, "ping"), [H.host, "Origin: http://evil", H.accept, H.type])] },
  "sessions": { options: { sessions: true, enableJsonResponse: true }, steps: [
    send(rpc(1, "ping")), send([init(), rpc(1, "ping")]), send(init()), send(rpc(1, "ping")), send(rpc(1, "ping"), [...all, "Mcp-Session-Id: other"]), send(rpc(1, "ping"), [...all, session]), send(init(), [...all, session]), send([init(5), init(6)], [...all, session]),
    send(rpc(null, "notifications/initialized"), [...all, session]), send(rpc(2, "ping"), [...all, session, "MCP-Protocol-Version: 3"]), send(undefined, [H.host], { method: "DELETE" }), send(undefined, [H.host, session, "Mcp-Protocol-Version: 0"], { method: "DELETE" }), send(undefined, [H.host, session], { method: "DELETE" })] },
  "a session refused": { options: { sessions: true, initFails: true }, steps: [send(init())] },
  "streams": { options: { sessions: true, notes: true }, steps: [
    send(init()), send(call(1, "progress", { steps: 2 }), [...all, session]), send([call(2, "progress", { steps: 1 }), rpc(3, "ping"), rpc(null, "notifications/initialized")], [...all, session]),
    get([session]), get([session]), server("log", { data: "één" }), { op: "none", wait: 3, until: "één" }, send(call(4, "log", { level: "info" }), [...all, session]), server("closeStandalone"), { op: "none", wait: 3 },
    get([session]), send(call(5, "wait"), [...all, session], { until: "" }), send(call(6, "wait"), [...all, session], { until: "" }), send(rpc(null, "notifications/cancelled", { requestId: 5 }), [...all, session]), server("closeStream", { id: 6 }), { op: "none", wait: 8 }, server("closeStream", { id: 77 }), server("close"), { op: "none", wait: 6 }, { op: "none", wait: 7 }] },
  "streams of one request": { options: { fresh: true }, steps: [rpc(1, "ping"), rpc(1, "nope"), rpc(1, "tools/list"), rpc(1, "resources/list"), init(), call(1, "noargs"), call(1, "echo", { text: "x" }), call(1, "echo", {}), call(1, "nope"), call(1, "output", { mode: "good" }), call(1, "log", { level: "info" }), [rpc(1, "ping"), rpc(2, "ping")], rpc(1, "ping", {})].map((m) => send(m)) },
  "a client that leaves": { options: { sessions: true, notes: true }, steps: [send(init()), get([session]), { op: "drop", of: 1 }, get([session]), send(call(1, "wait"), [...all, session], { until: "" }), { op: "drop", of: 3 }, send(rpc(null, "notifications/cancelled", { requestId: 1 }), [...all, session]), send(rpc(2, "ping"), [...all, session])] },
  "an event store": { options: { sessions: true, store: "good", retryInterval: 250 }, steps: [
    send(init(0, "2025-11-25")), send(call(1, "progress", { steps: 2 }), [...all, session]), send(call(2, "progress", { steps: 2 }), [...all, session, "MCP-Protocol-Version: 2025-11-25"]), server("log", { data: 1 }), get([session]), server("log", { data: 2 }), { op: "none", wait: 3, until: "\"data\":2" },
    get([session, "Last-Event-ID: nope"]), get([session, "Last-Event-ID: s4-e11"]), server("closeStandalone"), { op: "none", wait: 3 }, get([session, "Last-Event-ID: s4-e10"], "e11"),
    get([session, "Last-Event-ID: s3-e7"], "e9"), server("close"), { op: "none", wait: 6 }, { op: "none", wait: 7 }] },
  "a store that knows no streams": { options: { sessions: true, store: "blind" }, steps: [send(init(0, "2025-11-25")), send(call(1, "progress", { steps: 2 }), [...all, session, "MCP-Protocol-Version: 2025-11-25"]), get([session, "Last-Event-ID: s2-e3"], "e6"), get([session, "Last-Event-ID: s2-e3"], "e6"), get([session, "Last-Event-ID: ?"])] },
  "a store that fails": { options: { sessions: true, store: "failing" }, steps: [send(init()), get([session, "Last-Event-ID: 1"])] },
  "a full store": { options: { sessions: true, store: "full" }, steps: [send(init(0, "2025-11-25")), send(rpc(1, "ping"), [...all, session])], stuck: true }
};
const out = [];
for (const [name, program] of Object.entries(programs)) {
  if (program.stuck) program.steps.pop();
  delete program.stuck;
  const timer = setTimeout(() => { console.error("stuck:", name); process.exit(1); }, 5000);
  out.push({ name, ...program, log: await run(program) });
  clearTimeout(timer);
}
golden("http", out);
