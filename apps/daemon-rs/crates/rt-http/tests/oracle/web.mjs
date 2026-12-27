// Programs of undici.request and fetch against a scripted TCP server. web_test.rs runs the same ones and compares what
// each call got and what went over the wire. `node web.mjs [random programs] [out file] [seed]`; `one <file>` shows one.
import net from "node:net";
import { createRequire } from "node:module";
import { readFileSync, writeFileSync } from "node:fs";
import zlib from "node:zlib";
import { createHash } from "node:crypto";
import { fetchPrograms } from "./web-fetch.mjs";

process.env.CI = "1"; // MockAgent's table without colours

const root = new URL("../../../../../../", import.meta.url);
const require = createRequire(new URL("apps/daemon/package.json", root));
// `request` is the npm package's, as the daemon has it; fetch is Node's own, and so are its agents.
const npm = require("undici"), own = require(new URL("node_modules/.pnpm/undici@7.30.1/node_modules/undici/index.js", root).pathname);
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const clean = (s) => String(s).replace(/:\d{4,5}(?!\d)/g, ":PORT");
const shape = (e, depth = 0) => (e === undefined || e === null || depth > 4 ? e ?? null : {
  name: e.name, message: clean(e.message), code: e.code ?? null, ...(e.cause === undefined ? {} : { cause: shape(e.cause, depth + 1) }),
});

/** The length of the first whole request in `text`, or 0. */
function whole(text) {
  const head = text.indexOf("\r\n\r\n") + 4;
  if (head === 3) return 0;
  const h = text.slice(0, head).toLowerCase();
  if (/\r\ntransfer-encoding: chunked/.test(h)) {
    const at = text.indexOf("0\r\n\r\n", head);
    return at < 0 ? 0 : at + 5;
  }
  const n = head + Number(/\r\ncontent-length: (\d+)/.exec(h)?.[1] ?? 0);
  return text.length < n ? 0 : n;
}
/** Answers the requests of each connection with its replies, in turn; more requests than replies are left waiting. */
function serve(connections, wire) {
  const open = new Set();
  const server = net.createServer({ noDelay: true }, (s) => {
    const replies = connections[Math.min(wire.length, connections.length - 1)] ?? [];
    const got = [];
    wire.push(got);
    open.add(s);
    s.on("error", () => {});
    s.on("close", () => open.delete(s));
    let text = "", turn = Promise.resolve();
    const play = (reply) => (turn = turn.then(async () => {
      for (const step of reply ?? []) {
        if (typeof step === "string") s.write(Buffer.from(step.replaceAll(":PORT", `:${s.localPort}`), "latin1"));
        else if (step[0] === "repeat") s.write(step[1].repeat(step[2]));
        else if (step[0] === "base64") s.write(Buffer.from(step[1], "base64"));
        else if (step[0] === "wait") await wait(step[1]);
        else if (step[0] === "end") s.end();
        else if (step[0] === "destroy") s.destroy();
        else if (step[0] === "reset") s.resetAndDestroy();
      }
    }));
    if (replies[0]?.[0] === "first") play(replies[0].slice(1));
    s.on("data", (c) => {
      text += c.toString("latin1");
      for (let n; (n = whole(text)); ) {
        got.push(clean(text.slice(0, n)));
        text = text.slice(n);
        play(replies[got.length - (replies[0]?.[0] === "first" ? 0 : 1)]);
      }
    });
  });
  return new Promise((r) => server.listen(0, "127.0.0.1", () => r({ port: server.address().port, stop: () => { server.close(); open.forEach((s) => s.destroy()); } })));
}
/** A body given as pieces: strings, and what happens between them. */
async function* pieces(list) {
  for (const p of list) {
    if (typeof p === "string") yield Buffer.from(p);
    else if (p[0] === "repeat") yield Buffer.from(p[1].repeat(p[2]));
    else if (p[0] === "wait") await wait(p[1]);
    else if (p[0] === "fail") throw new Error(p[1]);
  }
}
const web = (list) => {
  const it = pieces(list);
  return new ReadableStream({ async pull(c) { const { value, done } = await it.next(); done ? c.close() : c.enqueue(value); } });
};
const asBody = (b, make) => (Array.isArray(b) ? make(b) : b?.params ? new URLSearchParams(b.params) : b?.bytes ? Buffer.from(b.bytes, "latin1") : b);
function signalOf(s) {
  if (s === undefined) return undefined;
  if (s === "now") return AbortSignal.abort();
  if (s === "reason") return AbortSignal.abort(new Error("because"));
  if (typeof s === "number") { const c = new AbortController(); setTimeout(() => c.abort(), s); return c.signal; }
  return AbortSignal.timeout(s.timeout);
}

const calls = {
  async request(o, base, dispatcher) {
    const { op, path, body, signal, read, after, ...rest } = o;
    const r = await npm.request(path.startsWith("/") ? base + path : path, { dispatcher, ...rest, body: asBody(body, pieces), signal: signalOf(signal) });
    const out = { status: r.statusCode, headers: Object.entries(r.headers) };
    r.body.on("error", () => {});
    if (after) await wait(after);
    try {
      if (read === "dump") await r.body.dump();
      else if (read === "destroy") { r.body.destroy(); await wait(5); out.errored = shape(r.body.errored); }
      else if (read === "iterate") { let t = ""; for await (const c of r.body) t += c.toString("latin1"); out.body = t; }
      else if (read === "first") { out.body = ""; for await (const c of r.body) { out.body = String(c).slice(0, 1); break; } }
      else if (read === "bytes") out.body = [...new Uint8Array(await r.body.arrayBuffer())];
      else out.body = await r.body[read ?? "text"]();
    } catch (e) { out.failed = shape(e); }
    if (Object.keys(r.trailers).length) out.trailers = r.trailers;
    return out;
  },
  async fetch(o, base, dispatcher) {
    const { op, path, body, signal, read, after, ...rest } = o;
    const init = { dispatcher, ...rest, signal: signalOf(signal) };
    if (body !== undefined) init.body = asBody(body, web);
    if (Array.isArray(body)) init.duplex = "half";
    const r = await fetch(path.startsWith("/") ? base + path : path, init);
    const out = { status: r.status, text: r.statusText, ok: r.ok, type: r.type, redirected: r.redirected, url: clean(r.url), headers: [...r.headers], none: r.body === null };
    if (after) await wait(after);
    try {
      if (read === "cancel") { await r.body?.cancel(); out.used = r.bodyUsed; }
      else if (read === "iterate") { let t = ""; for await (const c of r.body ?? []) t += Buffer.from(c).toString("latin1"); out.body = t; }
      else if (read === "first") { const rd = r.body.getReader(); const { value, done } = await rd.read(); out.body = done ? null : Buffer.from(value).toString("latin1").slice(0, 1); await rd.cancel(); rd.releaseLock(); }
      else if (read === "bytes") out.body = [...new Uint8Array(await r.arrayBuffer())];
      else if (read === "twice") { out.body = await r.text(); await r.text(); }
      else out.body = await r[read ?? "text"]();
    } catch (e) { out.failed = shape(e); }
    return out;
  },
};
export async function run(p) {
  const wire = [], results = [];
  const server = await serve(p.server, wire);
  const base = `http://127.0.0.1:${server.port}`;
  const undici = p.ops.some((o) => o.op === "fetch") && !p.mocks ? own : npm;
  const { pin, through, connectTimeout, ...options } = p.agent ?? {};
  if (pin) {
    const lookup = (host, o, cb) => {
      if (pin === "never") return;
      if (pin === "refuse") cb(Object.assign(new Error(`Refusing to resolve ${host}`), { code: "ENOTFOUND" }), "", 0);
      else if (o.all) cb(null, pin.map((address) => ({ address, family: 4 })));
      else cb(null, pin[0], 4);
    };
    const to = undici.buildConnector({ lookup, timeout: connectTimeout });
    options.connect = through ? (o, cb) => to({ ...o, port: String(server.port) }, cb) : { lookup, timeout: connectTimeout };
  }
  let agent = new undici.Agent(options);
  if (p.mocks) {
    agent = new undici.MockAgent({ agent });
    if (p.netConnect !== undefined) agent.disableNetConnect();
    if (p.netConnect) agent.enableNetConnect(p.netConnect);
    for (const m of p.mocks) {
      const i = agent.get(m.origin).intercept(m.on);
      if (m.defaults) i.defaultReplyHeaders(m.defaults);
      if (m.length) i.replyContentLength();
      const scope = m.error ? i.replyWithError(new Error(m.error)) : i.reply(m.status, m.body, { headers: m.headers, trailers: m.trailers });
      if (m.times) scope.times(m.times);
      if (m.persist) scope.persist();
      if (m.delay) scope.delay(m.delay);
    }
  }
  const going = [];
  for (const [i, o] of p.ops.entries()) {
    results[i] = "pending";
    if (o.op === "pending mocks") { try { agent.assertNoPendingInterceptors(); results[i] = "none"; } catch (e) { results[i] = shape(e); } continue; }
    if (o.op === "wait") { await wait(o.ms); results[i] = null; continue; }
    if (o.op === "close" || o.op === "destroy") {
      const e = o.error ? new Error(o.error) : null;
      going.push((o.op === "close" ? agent.close() : agent.destroy(e)).then(() => (results[i] = "ok"), (e) => (results[i] = shape(e))));
      if (!o.along) await Promise.race([going.at(-1), wait(1500)]);
      continue;
    }
    const url = o.closed ? base.replace(/\d+$/, "1") : base;
    const { along, closed, ...rest } = o;
    going.push(calls[o.op](rest, url, agent).then((r) => (results[i] = r), (e) => (results[i] = { error: shape(e) })));
    if (!along) { await Promise.race([going.at(-1), wait(1500)]); await wait(4); }
  }
  await Promise.race([Promise.all(going), wait(1500)]);
  await wait(10);
  // Connections nobody asked anything on come and go with the timing. Long texts by their length and digest.
  const out = JSON.parse(JSON.stringify({ results, wire: wire.filter((c) => c.length) }, (_, v) => (typeof v === "string" && v.length > 2000 ? `${v.length} ${createHash("sha1").update(v).digest("hex")}` : v)));
  server.stop();
  (p.mocks ? agent.close() : agent.destroy()).catch(() => {});
  return out;
}

// --- named programs ---
const ok = (body = "hi", more = "") => `HTTP/1.1 200 OK\r\n${more}Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${Buffer.from(body).toString("latin1")}`;
const rq = (more = {}) => ({ op: "request", path: "/", ...more });
const named = {
  "headers of the answer": { server: [[["HTTP/1.1 200 Yes  sir \r\nX-T:  a b \t \r\nX-U: \r\nx-h: caf\xe9 \xc3\xa9\r\nset-cookie: a\r\nSet-Cookie: b\r\nx-u: 2\r\nContent-Length: 2\r\n\r\nhi"]]], ops: [rq({ path: "/a?b#c" })] },
  "content-disposition": { server: [[[ok("hi", "Content-Disposition: attachment; filename=\"\xc3\xa9.txt\"\r\n")]]], ops: [rq()] },
  "methods and bodies": { agent: { connections: 1 },
    server: [Array(20).fill([ok()])],
    ops: [rq({ method: "POST" }), rq({ method: "POST", body: "caf\u00e9", headers: { "X-A": "1", "x-b": ["2", "3"] } }), rq({ body: "x" }), rq({ method: "GET", body: "x" }), rq({ method: "DELETE" }),
      rq({ method: "PATCH", body: ["a", "bc", ["wait", 5], "", "d"] }), rq({ method: "PUT", body: ["abc"], headers: { "content-length": "3" } }), rq({ method: "PUT", body: [] }), rq({ body: { bytes: "\xff\x00" }, method: "POST" }), rq({ method: "patch" })],
  },
  "head and no content": { agent: { connections: 1 }, server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n"]], [["HTTP/1.1 204 No Content\r\n\r\n"], ["HTTP/1.1 304 Not Modified\r\n\r\n"], [ok()]]], ops: [rq({ method: "HEAD" }), rq(), rq(), rq()] },
  "refused options": { agent: { connections: 1 },
    server: [[[ok()]]],
    ops: [rq({ headers: { "a b": "1" } }), rq({ headers: { a: "\u0100" } }), rq({ headers: { "transfer-encoding": "chunked" } }), rq({ headers: { "content-length": "x" } }), rq({ headers: { upgrade: "h2c" } }), rq({ headers: { "Keep-Alive": "5" } }),
      rq({ headers: { connection: "a b" } }), rq({ headers: { expect: "100-continue" } }), rq({ headers: { host: ["a", "b"] } }), rq({ method: "A B" }), rq({ headersTimeout: -1 }), rq({ bodyTimeout: -1 }), rq({ path: "ftp://x/" }), rq({ path: "nonsense" }), rq({ method: "PUT", body: "abc", headers: { "content-length": "4" } })],
  },
  "host and connection": { agent: { connections: 1 }, server: [[[ok()], [ok()]]], ops: [rq({ headers: { Host: "example.test", connection: "keep-alive" } }), rq({ headers: { connection: "close" } }), rq({ reset: true }), rq({ reset: false, method: "HEAD" })] },
  "body shorter than said": { agent: { connections: 1 }, server: [[[ok()]]], ops: [rq({ method: "PUT", body: ["ab"], headers: { "content-length": "3" } }), rq({ method: "PUT", body: ["abcd"], headers: { "content-length": "3" } }), rq({ method: "PUT", body: ["a", ["fail", "boom"]] })] },
  "no answer": { agent: { headersTimeout: 60 }, server: [[[]]], ops: [rq()] },
  "stalled body": { server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"]]], ops: [rq({ bodyTimeout: 60 })] },
  "slow but moving": { server: [[["HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na", ["wait", 50], "b", ["wait", 50], "c", ["wait", 50], "d"]]], ops: [rq({ bodyTimeout: 90 })] },
  "refused": { server: [[]], ops: [rq({ closed: true })] },
  "closed before the answer": { server: [[[["end"]]]], ops: [rq()] },
  "closed at once": { server: [[["first", ["destroy"]]]], ops: [rq({ method: "POST", body: "x" })] },
  "reset before the answer": { server: [[[["reset"]]]], ops: [rq()] },
  "closed within the head": { server: [[["HTTP/1.1 200 OK\r\nConte", ["end"]]]], ops: [rq()] },
  "closed within the body": { server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab", ["wait", 20], ["end"]]]], ops: [rq()] },
  "closed within the body, not kept": { server: [[["HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 5\r\n\r\nab", ["wait", 20], ["end"]]]], ops: [rq()] },
  "body to the end": { agent: { connections: 1 }, server: [[["HTTP/1.1 200 OK\r\n\r\nab", ["wait", 20], "cd", ["end"]]], [["HTTP/1.0 200 OK\r\n\r\nxy", ["end"]]]], ops: [rq(), rq()] },
  "chunks and trailers": { agent: { connections: 1 }, server: [[["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n1;x=y\r\nc\r\n0\r\nX-T: 1\r\nx-t: 2\r\n\r\n"], [ok()]]], ops: [rq(), rq({ read: "iterate" })] },
  "bad chunks": { server: [[["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\nzz\r\n"]]], ops: [rq()] },
  "chunks cut": { server: [[["HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n", ["wait", 20], ["end"]]]], ops: [rq()] },
  "not http": { server: [[["SSH-2.0-OpenSSH\r\n"]]], ops: [rq()] },
  "speaks first": { server: [[["first", "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"], [ok()]], [[ok()]]], ops: [rq({ method: "POST" }), rq()] },
  "more than asked": { server: [[[ok() + ok("again")], [ok()]], [[ok("second")]]], ops: [rq(), { op: "wait", ms: 20 }, rq()] },
  "informational": { agent: { connections: 1 }, server: [[["HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n", ok()]], [["HTTP/1.1 100 Continue\r\n\r\n", ok()]], [["HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: ws\r\n\r\n"]]], ops: [rq({ read: "text" }), rq({ reset: true }), rq({}), rq({})] },
  "headers too long": { agent: { maxHeaderSize: 200 }, server: [[[ok("hi", `X: ${"a".repeat(300)}\r\n`)]]], ops: [rq()] },
  "headers too long by default": { server: [[[ok("hi", `X: ${"a".repeat(17000)}\r\n`)]]], ops: [rq()] },
  "answer too big": { agent: { maxResponseSize: 3, connections: 1 }, server: [[[ok("abc")], [ok("abcd")]]], ops: [rq(), rq()] },
  "lengths in conflict": { server: [[["HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\nabc"]]], ops: [rq()] },
  "kept alive for as long as it says": { agent: { connections: 1 }, server: [[[ok("a", "Keep-Alive: timeout=2\r\n")], [ok("b")]], [[ok("c", "Keep-Alive: timeout=60, max=5\r\n")], [ok("d")]]], ops: [rq(), rq(), rq()] },
  "idle connections go": { agent: { keepAliveTimeout: 40, connections: 1 }, server: [[[ok("a")], [ok("b")]]], ops: [rq(), rq(), { op: "wait", ms: 80 }, rq()] },
  "closed while idle": { server: [[[ok("a"), ["wait", 20], ["end"]], [ok("b")]], [[ok("c")]]], ops: [rq(), { op: "wait", ms: 60 }, rq()] },
  "one connection, in turn": { agent: { connections: 1 }, server: [[[["wait", 20], ok("a")], [["wait", 10], ok("b")], [ok("c")]]], ops: [rq({ along: true, path: "/1" }), rq({ along: true, path: "/2" }), rq({ path: "/3" })] },
  "pipelined": { agent: { connections: 1, pipelining: 3 }, server: [[[ok("a")], [ok("b")], [ok("c")], [ok("d")]]], ops: [rq({ path: "/0" }), rq({ along: true, path: "/1" }), rq({ along: true, path: "/2" }), rq({ along: true, path: "/3", method: "POST" }), rq({ path: "/4" })] },
  "no pipelining": { agent: { pipelining: 0 }, server: [[[ok("a")], [ok("b")]]], ops: [rq(), rq()] },
  "requests per connection": { agent: { connections: 1, maxRequestsPerClient: 2 }, server: [[[ok("a")], [ok("b")], [ok("c")]]], ops: [rq(), rq(), rq(), rq()] },
  "many at once": { server: [[[["wait", 10], ok()], [ok()]]], ops: [rq({ along: true }), rq({ along: true }), rq({ along: true }), { op: "wait", ms: 40 }, rq()] },
  "two connections": { agent: { connections: 2 }, server: [[[["wait", 30], ok("x")], [ok("y")]]], ops: [rq({ along: true }), rq({ along: true }), rq({ along: true }), rq({ along: true })] },
  "aborted before": { server: [[[ok()]]], ops: [rq({ signal: "now" }), rq({ signal: "reason" })] },
  "aborted waiting": { agent: { connections: 1 }, server: [[[["wait", 200], ok()]]], ops: [rq({ signal: 20 }), rq({ signal: { timeout: 20 } }), rq({ signal: 20, along: true }), rq({ along: true })] },
  "aborted reading": { agent: { connections: 1 }, server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"]]], ops: [rq({ signal: 30 }), rq({ signal: { timeout: 30 } }), rq({ signal: 30, read: "iterate" })] },
  "body left": { agent: { connections: 1 }, server: [[[ok("abcdef")], [ok()]], [[ok()]]], ops: [rq({ read: "destroy" }), rq({ read: "dump" }), rq({ read: "first" }), rq({ read: "json" }), rq({ read: "bytes" })] },
  "json": { agent: { connections: 1 }, server: [[[ok('\ufeff{"a":[1,"\u00e9"]}')], [ok("")], [ok("{")]]], ops: [rq({ read: "json" }), rq({ read: "json" }), rq({ read: "json" })] },
  "closing": { server: [[[["wait", 30], ok("a")]]], ops: [rq({ along: true }), { op: "wait", ms: 10 }, { op: "close", along: true }, rq(), { op: "close" }, { op: "destroy" }, rq()] },
  "destroying": { server: [[[["wait", 100], ok("a")]]], ops: [rq({ along: true }), { op: "wait", ms: 10 }, { op: "destroy" }, rq(), { op: "close" }] },
  "destroying for a reason": { server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"]]], ops: [rq({ along: true }), { op: "wait", ms: 20 }, { op: "destroy", error: "enough" }] },
  "large body": { agent: { connections: 1 }, server: [[["HTTP/1.1 200 OK\r\nContent-Length: 300000\r\n\r\n", ["repeat", "z", 300_000]], [ok()]]], ops: [rq({ after: 30 }), rq({ method: "POST", body: [["repeat", "q", 100_000], ["repeat", "r", 100_000]] })] },
  "pinned addresses": { agent: { connections: 1, pin: ["127.0.0.1"], through: true }, server: [[[ok()], [ok()]]], ops: [rq({ path: "http://site.test/a" }), rq({ path: "http://site.test/b" }), rq({ path: "http://other.test/c" })] },
  "first address answers": { agent: { pin: ["127.0.0.1", "127.0.0.2"], through: true }, server: [[[ok()]]], ops: [rq({ path: "http://site.test/a" })] },
  "refused by the lookup": { agent: { pin: "refuse" }, server: [[]], ops: [rq({ path: "http://site.test/a" }), rq({ path: "https://site.test/a" })] },
  "lookup without an end": { agent: { pin: "never", connectTimeout: 60 }, server: [[]], ops: [rq({ path: "http://site.test/a" }), rq({ path: "http://site.test:81/a" }), rq({ path: "https://site.test/a" })] },
  "mocks": {
    server: [[[ok("real")], [ok("again")]]], netConnect: false,
    mocks: [
      { origin: "https://acme.com", on: { path: "/" }, status: 200, body: "<html>", headers: { "Content-Type": "text/html", "Set-Cookie": ["a", "b"] }, times: 2 },
      { origin: "https://acme.com", on: { path: "/q?b=1&a=2" }, status: 404, body: "" },
      { origin: "https://acme.com", on: { path: "/post", method: "POST", body: "x" }, status: 201, body: "made", length: true, defaults: { "x-d": "1" }, trailers: { t: "v" }, delay: 5 },
      { origin: "https://acme.com", on: { path: "/h", headers: { "x-key": "k" } }, status: 200, body: "h", persist: true },
      { origin: "https://acme.com", on: { path: "/broken" }, error: "no route" },
      { origin: "https://acme.com", on: { path: "/unused?z=1" }, status: 302, body: "", persist: true },
      { origin: "https://acme.com", on: { path: "/unused", method: "delete" }, status: 503, body: "", times: 3 },
    ],
    ops: [rq({ path: "https://acme.com/" }), rq({ path: "https://acme.com/" }), rq({ path: "https://acme.com/" }), rq({ path: "https://acme.com/q?a=2&b=1" }), rq({ path: "https://acme.com/post" }), rq({ path: "https://acme.com/post", method: "POST", body: "y" }),
      rq({ path: "https://acme.com/post", method: "POST", body: "x" }), rq({ path: "https://acme.com/h", headers: { a: "1" } }), rq({ path: "https://acme.com/h", headers: { "X-Key": "k" } }), rq({ path: "https://acme.com/h", headers: { "x-key": "k" } }), rq({ path: "https://acme.com/broken" }), rq({ path: "https://other.test/x" }),
      rq({ path: "/" }), { op: "pending mocks" }, { op: "close" }, rq({ path: "https://acme.com/h" })],
  },
  "mocks beside the network": { server: [[[ok("real")]]], netConnect: "elsewhere", mocks: [{ origin: "http://acme.com", on: { path: "/" }, status: 200, body: "one" }], ops: [rq({ path: "http://acme.com/no" }), rq({ path: "http://acme.com/" }), { op: "pending mocks" }] },
  "mocks and the rest is sent": { server: [[[ok("real")]]], mocks: [{ origin: "http://acme.com", on: { path: "/" }, status: 200, body: "one" }], ops: [rq(), { op: "pending mocks" }] },
  "answered before the body is sent": { server: [[[ok("early")], [ok()]], [[ok("other")]]], ops: [rq({ method: "POST", body: ["a", ["wait", 30], "b"] }), rq()] },
};

// --- random ones ---
let seed = Number(process.argv[4] ?? 11);
const rnd = (n) => { seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return Math.floor((((t ^ (t >>> 14)) >>> 0) / 4294967296) * n); };
const pick = (l) => l[rnd(l.length)];
const chunked = (b) => { let t = ""; while (b) { const n = 1 + rnd(b.length); t += `${n.toString(16)}\r\n${b.slice(0, n)}\r\n`; b = b.slice(n); } return t + "0\r\n" + (rnd(4) ? "" : "X-Tr: v\r\n") + "\r\n"; };
const BODIES = ["", "a", "hello world", "caf\xc3\xa9", '{"a":1}', "\xef\xbb\xbfbom", "x".repeat(900), "\xff\xfe"];
function answer(redirects) {
  if (rnd(25) === 0) return pick([[], ["HTTP/1.1 200"], ["nonsense\r\n\r\n"], [["end"]], [["reset"]], ["HTTP/1.1 200 OK\r\nBad(Header: 1\r\n\r\n"]]);
  const lines = [], b = pick(BODIES);
  let status = pick([200, 200, 200, 201, 204, 205, 304, 400, 404, 500, 503]);
  if (redirects && rnd(3) === 0) {
    status = pick([301, 302, 303, 307, 308]);
    if (rnd(12)) lines.push(`Location: ${pick(["/next", "next?q=1", "#frag", "//127.0.0.1:1/", "/caf\xc3\xa9", "http://[", "ftp://x/", "?a=b#c"])}`);
  }
  const http = rnd(10) ? "HTTP/1.1" : "HTTP/1.0";
  for (let i = rnd(3); i > 0; i--) lines.push(pick(["X-A: 1", "x-a: 2", "Set-Cookie: a=b", "Set-Cookie: c", "X-Empty:", "x-s:  padded  ", "Content-Type: text/plain", "Keep-Alive: timeout=5", "Keep-Alive: timeout=1", "X-L: \xe9"]));
  if (rnd(6) === 0) lines.push(`Connection: ${pick(["close", "keep-alive"])}`);
  let data = b, coding = null;
  if (redirects && rnd(4) === 0) {
    coding = pick(["gzip", "x-gzip", "deflate", "br", "zstd", "raw", "nope", "gzip, br", "GZIP"]);
    const raw = Buffer.from(b, "latin1");
    const one = { gzip: zlib.gzipSync, "x-gzip": zlib.gzipSync, GZIP: zlib.gzipSync, deflate: zlib.deflateSync, br: zlib.brotliCompressSync, zstd: zlib.zstdCompressSync, raw: zlib.deflateRawSync, nope: (x) => x, "gzip, br": (x) => zlib.brotliCompressSync(zlib.gzipSync(x)) };
    data = one[coding](raw).toString("latin1");
    if (rnd(10) === 0) data = data.slice(0, -3);
    if (rnd(12) === 0) data = `?${data}`;
    lines.push(`Content-Encoding: ${coding === "raw" ? "deflate" : coding}`);
  }
  const how = rnd(12), out = [];
  if (rnd(15) === 0) out.push("HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\n");
  let end = false;
  const none = status === 204 || status === 304;
  if (none) data = "";
  else if (how < 6) lines.push(`Content-Length: ${data.length + (rnd(20) ? 0 : 1 + rnd(3))}`);
  else if (how < 11 && http === "HTTP/1.1") { lines.push("Transfer-Encoding: chunked"); data = chunked(data); if (rnd(25) === 0) data = data.slice(0, -2); }
  else end = true;
  if (rnd(10) === 0) end = true;
  const redirect = status > 300 && status < 309 && status !== 304;
  if (redirect && how < 11) end = false;
  if (!redirect && data.length && rnd(30) === 0) { data = data.slice(0, rnd(data.length)); end = true; }
  const text = `${http} ${status} ${pick(["OK", "OK", "", "Not \xc3\xa9"])}\r\n${lines.map((l) => l + "\r\n").join("")}\r\n${data}`;
  // Cut into pieces far enough apart that both sides get them so; never within the status text, of which undici
  // would keep the last piece only, nor within the body of a redirect: whether its connection is free for the next
  // request would be a race.
  const line = text.indexOf("\n"), whole = redirect ? text.indexOf("\r\n\r\n") : text.length;
  for (let at = 0; at < text.length; ) { let n = Math.max(rnd(3) ? text.length - at : 1 + rnd(Math.min(400, text.length - at)), at ? 0 : line); if (at + n > whole) n = text.length - at; out.push(text.slice(at, at + n)); at += n; if (at < text.length && out.length < 6) out.push(["wait", 4]); }
  if (end) out.push(["wait", 8], ["end"]);
  return out;
}
function call(kind) {
  const o = { op: kind, path: pick(["/", "/a?b=c", "/%20x", "/p#f"]) };
  if (rnd(2)) o.method = pick(["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH", "OPTIONS", "get", "post", "delete"]);
  if (rnd(2)) {
    const h = {};
    for (let i = rnd(4); i > 0; i--) h[pick(["X-One", "x-two", "Accept", "Content-Type", "authorization", "Cookie", "User-Agent", "If-None-Match", "Range", "Accept-Encoding", "cache-control", "accept-language"])] = pick(["1", "a b", "text/plain", "", "x, y", "caf\u00e9"]);
    o.headers = h;
  }
  const bodyless = kind === "fetch" && ["GET", "HEAD", "get", undefined].includes(o.method);
  if (rnd(2) && (!bodyless || rnd(20) === 0)) o.body = pick(["", "text", "caf\u00e9", { params: { a: "1 2", b: "\u00e9" } }, ["one", "two"], ["one", ["wait", 3], "two"], [], { bytes: "\xff\x00" }]);
  if (kind === "request" && o.body?.params) o.body = "a=b";
  if (rnd(3) === 0) o.read = pick(["json", "bytes", "iterate", ...(kind === "fetch" ? ["cancel", "twice"] : ["dump"])]);
  if (kind === "fetch" && rnd(5) === 0) o.redirect = pick(["manual", "error", "follow"]);
  return o;
}
function program(kind) {
  const p = { agent: {}, server: [], ops: [] };
  if (rnd(3) === 0) p.agent.connections = 1;
  if (rnd(8) === 0) p.agent.pipelining = pick([0, 2]);
  if (kind === "request" && rnd(10) === 0) p.agent.maxResponseSize = 100;
  p.agent.headersTimeout = 600;
  p.agent.bodyTimeout = 800;
  for (let i = 1 + rnd(3); i > 0; i--) p.server.push(Array.from({ length: 1 + rnd(4) }, () => answer(kind === "fetch")));
  for (let i = 1 + rnd(4); i > 0; i--) { p.ops.push(call(kind)); p.ops.push({ op: "wait", ms: 15 }); }
  return p;
}

if (process.argv[2] === "one") {
  console.log(JSON.stringify(await run(JSON.parse(readFileSync(process.argv[3], "utf8"))), null, 1));
  process.exit();
}

const kinds = (process.env.KINDS ?? "request,fetch").split(",");
const all = Object.entries({ ...(kinds.includes("request") ? named : {}), ...(kinds.includes("fetch") ? fetchPrograms : {}) });
for (let i = 0; i < Number(process.argv[2] ?? 300); i++) all.push([`random ${i}`, program(pick(kinds))]);
const out = [];
let next = 0;
await Promise.all(Array.from({ length: 24 }, async () => { while (next < all.length) { const i = next++; out[i] = [...all[i], await run(structuredClone(all[i][1]))]; } }));
writeFileSync(process.argv[3] ?? new URL("../golden/web.json", import.meta.url), out.map((x, i) => (i ? "," : "[") + JSON.stringify(x)).join("\n") + "]\n");
process.exit();
