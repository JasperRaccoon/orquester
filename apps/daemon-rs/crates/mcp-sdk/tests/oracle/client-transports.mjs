// What the two HTTP client transports ask for, and tell, when a scripted `fetch` answers; on a mocked clock.
import { mock } from "node:test";
import { golden, sdk } from "./lib.mjs";
const { StreamableHTTPClientTransport } = await sdk("client/streamableHttp.js");
const { SSEClientTransport } = await sdk("client/sse.js");

mock.timers.enable({ apis: ["setTimeout"] });
const settle = async () => { for (let i = 0; i < 15; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const error = (e) => ({ name: e.name, message: e.message, ...(e.code !== undefined && e.name !== "AbortError" && { code: e.code }) });

async function run({ kind, url = "http://host/mcp", options = {}, steps }) {
  const log = [], calls = [];
  const note = (...entry) => log.push(JSON.parse(JSON.stringify(entry)));
  const fetch = (to, init = {}) => {
    const n = calls.length;
    const headers = [...new Headers(init.headers).entries()];
    note("fetch", n, init.method ?? "GET", String(to), headers, init.body ?? null, { signal: !!init.signal, redirect: init.redirect ?? null });
    const call = {};
    calls.push(call);
    return new Promise((resolve, reject) => {
      Object.assign(call, { resolve, reject });
      init.signal?.addEventListener("abort", () => { note("aborted", n); reject(init.signal.reason); try { call.controller?.error(init.signal.reason); } catch {} });
    });
  };
  const Transport = kind === "sse" ? SSEClientTransport : StreamableHTTPClientTransport;
  const transport = new Transport(new URL(url), { fetch, ...options });
  transport.onmessage = (m) => note("message", m);
  transport.onerror = (e) => note("onerror", error(e));
  transport.onclose = () => note("onclose");
  const track = (id, promise) => void promise.then(() => note("done", id), (e) => note("failed", id, error(e)));
  for (const { op, ...s } of steps) {
    const call = calls[s.fetch];
    if (op === "start") track("start", transport.start());
    else if (op === "send") track(s.id, transport.send(s.message, { ...s.options, ...(s.tokens && { onresumptiontoken: (t) => note("token", t) }) }));
    else if (op === "answer") {
      const body = s.body === "stream" ? new ReadableStream({ start(c) { call.controller = c; }, cancel() { note("cancelled", s.fetch); } }) : s.body ?? null;
      call.resolve(new Response(body, { status: s.status ?? 200, statusText: s.statusText, headers: s.headers }));
    }
    else if (op === "fail") call.reject(s.aborted ? new DOMException("This operation was aborted", "AbortError") : Object.assign(new TypeError("fetch failed"), { cause: s.many ? new AggregateError(s.many.map((m) => new Error(m)), "") : s.cause && new Error(s.cause) }));
    else if (op === "chunk") call.controller.enqueue(s.bytes ? Buffer.from(s.bytes, "base64") : new TextEncoder().encode(s.text));
    else if (op === "end") call.controller.close();
    else if (op === "break") call.controller.error(new TypeError("terminated"));
    else if (op === "advance") mock.timers.tick(s.ms);
    else if (op === "close") track("close", transport.close());
    else if (op === "terminate") track("terminate", transport.terminateSession());
    else if (op === "resume") track("resume", transport.resumeStream(s.token, { onresumptiontoken: (t) => note("token", t) }));
    else if (op === "version") transport.setProtocolVersion(s.version);
    else if (op === "info") note("info", transport.sessionId ?? null, transport.protocolVersion ?? null);
    else throw new Error(op);
    await settle();
  }
  const seen = [...log];
  await transport.close().catch(() => {});
  await settle();
  return seen;
}

const start = { op: "start" }, close = { op: "close" };
const request = (id, method = "ping") => ({ jsonrpc: "2.0", id, method });
const send = (message, more) => ({ op: "send", id: `s${message.id ?? ""}`, message, ...more });
const json = { "content-type": "application/json" }, events = { "content-type": "text/event-stream" };
const answer = (fetch, more) => ({ op: "answer", fetch, ...more });
const stream = (fetch, headers) => answer(fetch, { headers: { ...events, ...headers }, body: "stream" });
const chunk = (fetch, text) => ({ op: "chunk", fetch, text });
const event = (message, id) => `${id === undefined ? "" : `id: ${id}\n`}data: ${JSON.stringify(message)}\n\n`;
const result = (id) => ({ jsonrpc: "2.0", id, result: {} });
const initialized = { jsonrpc: "2.0", method: "notifications/initialized" };
const advance = (ms) => ({ op: "advance", ms });

const http = {
  "json": { steps: [start, start, { op: "info" }, send(request(1)), answer(0, { headers: { ...json, "mcp-session-id": "S" }, body: JSON.stringify(result(1)) }), { op: "version", version: "2025-06-18" }, { op: "info" }, send(request("é")), answer(1, { headers: { "content-type": "application/json; charset=utf-8" }, body: JSON.stringify([result("é"), { jsonrpc: "2.0", method: "x" }]) }), close, close, send(request(3))] },
  "before it starts": { steps: [send(request(1)), answer(0, { headers: json, body: JSON.stringify(result(1)) })] },
  "headers of one's own": { options: { requestInit: { headers: { Authorization: "Bearer x", "MCP-Session-Id": "mine", accept: "a/b", "X-Two": "1" }, redirect: "manual", method: "PUT", body: "no" }, sessionId: "given" }, steps: [start, { op: "info" }, { op: "version", version: "v" }, send(initialized), answer(0, { status: 202 }), answer(1, { status: 405 }), { op: "terminate" }, answer(2, { status: 200 }), { op: "info" }, { op: "terminate" }] },
  "the same name twice": { options: { requestInit: { headers: { "mcp-protocol-version": "own", "mcp-session-id": "own" } }, sessionId: "given" }, steps: [start, { op: "version", version: "v" }, send(request(1))] },
  "answers that are none": { steps: [start,
    send(request(1)), answer(0, { headers: json, body: "{" }), send(request(2)), answer(1, { headers: json, body: "{\"a\":1}" }), send(request(3)), answer(2, { headers: { "content-type": "text/html" }, body: "<p>" }), send(request(4)), answer(3, {}), send(request(5)), answer(4, { status: 500, statusText: "Oops", body: "it broke é" }), send(request(6)), answer(5, { status: 404 }),
    send(request(7)), answer(6, { status: 401, headers: { "www-authenticate": "Bearer" }, body: "who" }), send(request(8)), { op: "fail", fetch: 7, cause: "connect ECONNREFUSED" }, send(request(9)), answer(8, { status: 202 }), send(request(10)), answer(9, { headers: json, body: "[]" }), send(request(11)), answer(10, { headers: json, body: JSON.stringify([result(11), 5]) })] },
  "nothing asked": { steps: [start, send({ jsonrpc: "2.0", method: "n" }), answer(0, { headers: json, body: "stream" }), send(result(1)), answer(1, { status: 200 }), send({ jsonrpc: "2.0", method: "n" }), answer(2, { status: 202, body: "stream" }), send([request(1), { jsonrpc: "2.0", method: "n" }]), answer(3, { headers: json, body: JSON.stringify([result(1)]) })] },
  "a stream": { steps: [start, send(request(1), { tokens: true }), stream(0), chunk(0, event({ jsonrpc: "2.0", method: "progress" }, "e1").slice(0, 20)), chunk(0, event({ jsonrpc: "2.0", method: "progress" }, "e1").slice(20)), { op: "chunk", fetch: 0, bytes: Buffer.from("data: {\"jsonrpc\":\"2.0\",\"method\":\"é").subarray(0, -1).toString("base64") }, { op: "chunk", fetch: 0, bytes: Buffer.from([0xa9]).toString("base64") }, chunk(0, "\"}\n\nevent: other\ndata: 1\n\nid: e2\ndata:\n\ndata: {nope\n\ndata: {\"x\":1}\n\nevent: message\n" + event(result(1))), { op: "end", fetch: 0 }, advance(30000)] },
  "a stream that ends early": { steps: [start, send(request(1), { tokens: true }), stream(0), chunk(0, event({ jsonrpc: "2.0", method: "m" }, "e1")), { op: "end", fetch: 0 }, advance(999), advance(1), stream(1), chunk(1, "retry: 50\n" + event({ jsonrpc: "2.0", method: "m" }, "e2")), { op: "break", fetch: 1 }, advance(50), stream(2), chunk(2, event(result(1))), { op: "end", fetch: 2 }, advance(30000)] },
  "a stream with no ids is lost": { steps: [start, send(request(1)), stream(0), chunk(0, event({ jsonrpc: "2.0", method: "m" })), { op: "break", fetch: 0 }, advance(30000)] },
  "tries again so often": { steps: [start, send(initialized), answer(0, { status: 202 }), stream(1), { op: "end", fetch: 1 }, advance(1000), { op: "fail", fetch: 2 }, advance(1499), advance(1), answer(3, { status: 503, statusText: "Busy" }), advance(2250), advance(60000)] },
  "options of trying again": { options: { reconnectionOptions: { initialReconnectionDelay: 100, maxReconnectionDelay: 150, reconnectionDelayGrowFactor: 4, maxRetries: 3 } }, steps: [start, send(initialized), answer(0, { status: 202 }), stream(1, {}), { op: "end", fetch: 1 }, advance(100), { op: "fail", fetch: 2 }, advance(149), advance(1), { op: "fail", fetch: 3 }, advance(150), { op: "fail", fetch: 4 }, advance(1000)] },
  "closed while it waits to try": { steps: [start, send(initialized), answer(0, { status: 202 }), stream(1), { op: "end", fetch: 1 }, close, advance(5000)] },
  "closed while it reads": { steps: [start, send(request(1)), stream(0), send(request(2)), close, advance(5000)] },
  "the server's stream refused": { steps: [start, send(initialized), answer(0, { status: 202 }), answer(1, { status: 500, statusText: "No" }), advance(5000)] },
  "taken up again": { steps: [start, send(request("r"), { options: { resumptionToken: "e5" } }), stream(0), chunk(0, event({ jsonrpc: "2.0", method: "m" }, "e6") + event(result("other"), "e7")), { op: "end", fetch: 0 }, advance(5000), { op: "resume", token: "t" }, stream(1), chunk(1, event(result(9), "e8")), { op: "resume", token: "t" }, answer(2, { status: 400, statusText: "Bad" })] },
  "the session's end": { options: { sessionId: "S" }, steps: [start, { op: "terminate" }, answer(0, { status: 405 }), { op: "info" }] },
  "the session's end refused": { options: { sessionId: "S" }, steps: [start, { op: "terminate" }, answer(0, { status: 500, statusText: "No" }), { op: "info" }, { op: "terminate" }, { op: "fail", fetch: 1 }] }
};
const endpoint = "event: endpoint\ndata: /messages?s=1\n\n";
const sse = {
  "as it should be": { options: { requestInit: { headers: { authorization: "B", accept: "x" }, redirect: "error" } }, steps: [start, stream(0, { "x-a": "1" }), start, { op: "version", version: "v1" }, send(request(0)), chunk(0, endpoint), chunk(0, "event: message\nid: 4\n" + event(result(1)) + "data: {\n\ndata: {\"a\":1}\n\nevent: ping\ndata: x\n\n"), send(request(1)), answer(1, { status: 202, body: "Accepted" }), send(request(2)), answer(2, { status: 400, body: "bad session" }), send(request(3)), { op: "fail", fetch: 3, cause: "socket" }, close, send(request(4))] },
  "another endpoint": { steps: [start, stream(0), chunk(0, "event: endpoint\ndata: http://host/other?x=é\n\n"), send(request(1))] },
  "an endpoint elsewhere": { steps: [start, stream(0), chunk(0, "event: endpoint\ndata: https://host/other\n\n"), send(request(1))] },
  "an endpoint that is none": { steps: [start, stream(0), chunk(0, "event: endpoint\ndata: http://[\n\n"), send(request(1))] },
  "refused": { steps: [start, answer(0, { status: 401, body: "who" }), advance(3000)] },
  "nothing there": { steps: [start, answer(0, { status: 204 }), advance(3000)] },
  "no stream": { steps: [start, answer(0, { headers: json, body: "{}" }), advance(3000)] },
  "no body": { steps: [start, answer(0, { headers: events }), advance(3000)] },
  "nobody there": { steps: [start, { op: "fail", fetch: 0, cause: "connect ECONNREFUSED 127.0.0.1:1" }, advance(2999), advance(1), stream(1), chunk(1, endpoint), send(request(1))] },
  "nobody at any address": { steps: [start, { op: "fail", fetch: 0, many: ["a refused", "b refused"] }] },
  "failed for no reason": { steps: [start, { op: "fail", fetch: 0 }, close, advance(5000)] },
  "it ends and starts again": { steps: [start, stream(0), chunk(0, "retry: 10\n\nid: 7\n" + endpoint), { op: "end", fetch: 0 }, advance(10), stream(1), chunk(1, "event: endpoint\ndata: /second\n\n"), { op: "break", fetch: 1 }, advance(10), { op: "fail", fetch: 2, aborted: true }, advance(3000), send(request(1))] },
  "closed before it opens": { steps: [start, close, advance(3000)] },
  "closed before its endpoint": { steps: [start, stream(0), close, advance(3000)] }
};
const all = [];
for (const [kind, programs] of [["http", http], ["sse", sse]]) for (const [name, program] of Object.entries(programs)) all.push({ kind, name, ...program });
for (const program of all) program.log = await run(program);
golden("client-transports", all);
