// The original over loopback, for either side of a live test. Kinds: `json` (a server per request, as the daemon's),
// `sse` (sessions, answers as streams), `legacy` (the transport from before Streamable HTTP).
//   live.mjs server <kind>         prints its port, ends with its stdin
//   live.mjs client <kind> <url>   prints what it saw
//   live.mjs golden                writes what the original saw of itself; its twin is `src/live_test.rs`
import { randomUUID } from "node:crypto";
import http from "node:http";
import { golden, sdk } from "./lib.mjs";
import { makeServer } from "./tools.mjs";

async function serve(kind) {
  const { StreamableHTTPServerTransport } = await sdk("server/streamableHttp.js");
  const { SSEServerTransport } = await sdk("server/sse.js");
  const sessions = new Map();
  const front = http.createServer(async (req, res) => {
    const { searchParams } = new URL(req.url, "http://x");
    if (kind === "json") {
      const { server } = makeServer();
      const transport = new StreamableHTTPServerTransport({ sessionIdGenerator: undefined, enableJsonResponse: true });
      res.on("close", () => { void transport.close(); });
      await server.connect(transport);
      return transport.handleRequest(req, res);
    }
    if (kind === "legacy") {
      if (req.method === "POST") return sessions.get(searchParams.get("sessionId")).handlePostMessage(req, res);
      const transport = new SSEServerTransport("/messages", res);
      sessions.set(transport.sessionId, transport);
      return makeServer().server.connect(transport);
    }
    let transport = sessions.get(req.headers["mcp-session-id"]);
    if (!transport) {
      transport = new StreamableHTTPServerTransport({ sessionIdGenerator: () => randomUUID(), onsessioninitialized: (id) => { sessions.set(id, transport); }, onsessionclosed: (id) => { sessions.delete(id); } });
      await makeServer().server.connect(transport);
    }
    return transport.handleRequest(req, res);
  });
  await new Promise((resolve) => front.listen(0, "127.0.0.1", resolve));
  return front;
}

async function client(kind, url) {
  const { Client } = await sdk("client/index.js");
  const { StreamableHTTPClientTransport } = await sdk("client/streamableHttp.js");
  const { SSEClientTransport } = await sdk("client/sse.js");
  const T = await sdk("types.js");
  const log = {};
  const error = (e) => ({ name: e.name, message: e.message, ...(e.code !== undefined && { code: e.code }), ...(e.data !== undefined && { data: e.data }) });
  const note = async (name, promise) => { log[name] = await promise.catch(error) ?? null; };
  const c = new Client({ name: "live", version: "1" }, { capabilities: { roots: {} } });
  const heard = { logs: [], lists: 0 };
  let changed, logged;
  c.setRequestHandler(T.ListRootsRequestSchema, async () => ({ roots: [{ uri: "file:///r", name: "é" }] }));
  c.setNotificationHandler(T.LoggingMessageNotificationSchema, (n) => { heard.logs.push(n.params); logged?.(); });
  c.setNotificationHandler(T.ToolListChangedNotificationSchema, () => { heard.lists += 1; changed?.(); });
  const transport = kind === "legacy" ? new SSEClientTransport(new URL(url)) : new StreamableHTTPClientTransport(new URL(url));
  await note("connect", c.connect(transport));
  log.server = [c.getServerCapabilities(), c.getServerVersion(), c.getInstructions(), transport.protocolVersion ?? null, kind !== "sse" || transport.sessionId?.length === 36];
  await note("tools", c.listTools());
  await note("ping", c.ping());
  await note("echo", c.callTool({ name: "echo", arguments: { text: "héllo 😀\n", list: [{ id: "1", at: 2.5 }] }, _meta: { "x/y": 1 } }));
  await note("big", c.callTool({ name: "echo", arguments: { text: "€".repeat(60000) } }).then((r) => r.content[0].text.length));
  await note("invalid", c.callTool({ name: "echo", arguments: { text: 5 } }));
  await note("unknown", c.callTool({ name: "nope" }));
  await note("url", c.callTool({ name: "throws", arguments: { how: "url" } }));
  await note("malformed", c.callTool({ name: "throws", arguments: { how: "malformed" } }));
  await note("output", c.callTool({ name: "output", arguments: { mode: "error" } }));
  await note("content", c.callTool({ name: "content" }));
  await note("no method", c.request({ method: "own/thing", params: { a: 1 } }, T.EmptyResultSchema));
  await note("resources", c.listResources({ cursor: "c" }));
  await note("many", Promise.all([1, 2, 3, 4, 5].map((n) => c.callTool({ name: "echo", arguments: { text: `${n}` } }))));
  await note("timeout", c.callTool({ name: "wait" }, undefined, { timeout: 60 }));
  const abort = new AbortController();
  const waiting = c.callTool({ name: "wait" }, undefined, { signal: abort.signal });
  abort.abort(new Error("enough"));
  await note("cancelled", waiting);
  if (kind !== "json") {
    const progress = [];
    await note("progress", c.callTool({ name: "progress", arguments: { steps: 3 } }, undefined, { onprogress: (p) => progress.push(p) }));
    // The old transport drops those that come in one piece with the answer.
    log.progress = [log.progress, kind === "sse" ? progress : []];
    await note("ask", c.callTool({ name: "ask" }));
    await note("level", c.setLoggingLevel("info"));
    // The stream of a GET is a request of its own: it is open once something came through it.
    for (;;) {
      const now = new Promise((resolve) => { changed = resolve; });
      await c.callTool({ name: "change", arguments: { what: "disable" } });
      if (await Promise.race([now.then(() => true), new Promise((resolve) => setTimeout(resolve, 100))])) break;
    }
    await note("disabled", c.callTool({ name: "echo", arguments: { text: "x" } }));
    log.listed = (await c.listTools()).tools.map((t) => t.name);
    const now = new Promise((resolve) => { logged = resolve; });
    await note("log", c.callTool({ name: "log", arguments: { level: "error" } }));
    await now;
    log.heard = [heard.logs, heard.lists > 0];
  }
  if (kind === "sse") {
    await note("terminate", transport.terminateSession());
    log.session = transport.sessionId ?? null;
  }
  await note("close", c.close());
  await note("after", c.ping());
  return log;
}

const [what, kind, url] = process.argv.slice(2);
if (what === "server") {
  const front = await serve(kind);
  console.log(front.address().port);
  process.stdin.resume().on("end", () => process.exit(0));
} else if (what === "client") {
  // A pipe takes it bit by bit on macOS.
  process.stdout.write(JSON.stringify(await client(kind, url)), () => process.exit(0));
} else {
  const out = {};
  for (const k of ["json", "sse", "legacy"]) {
    const front = await serve(k);
    out[k] = await client(k, `http://127.0.0.1:${front.address().port}/mcp`);
    front.closeAllConnections();
    front.close();
  }
  golden("live", JSON.parse(JSON.stringify(out)));
  process.exit(0);
}
