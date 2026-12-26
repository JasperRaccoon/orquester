// What an app does from its first plugin to its last hook, and its WebSockets: node lifecycle.mjs
// `src/lifecycle_test.rs` plays each scene again; what a scene says must be the same.
import { createRequire } from "node:module";
import net from "node:net";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { Readable } from "node:stream";
import { once } from "node:events";
import { Fastify, daemon, here, websocketPlugin } from "./apps.mjs";
const fp = createRequire(daemon.resolve("@fastify/websocket"))("fastify-plugin");
const { WebSocket } = daemon("ws");

const deferred = () => { let resolve; const promise = new Promise((r) => { resolve = r; }); return { promise, resolve }; };
const turn = () => new Promise((resolve) => setImmediate(resolve));
const told = (e) => (e ? `${e.name} ${e.code ?? "-"} ${e.message}` : "fine");
const outcome = (promise) => promise.then(() => "fine", told);
const thrown = (f) => { try { f(); return "fine"; } catch (e) { return told(e); } };
const undated = (text) => text.replace(/\r\nDate: [^\r]*/g, "\r\nDate: now");
const exchange = (port, text) => new Promise((resolve) => {
  const socket = net.connect(port, "127.0.0.1");
  const chunks = [];
  socket.on("data", (c) => chunks.push(c)).on("error", () => {}).on("close", () => resolve(undated(Buffer.concat(chunks).toString("latin1"))));
  socket.write(Buffer.from(text, "latin1"));
});
const get = (path, more = "") => `GET ${path} HTTP/1.1\r\nHost: a\r\n${more}\r\n`;
const upgrade = (path, more = "") => get(path, `Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n${more}`);
const local = (app) => app.listen({ port: 0, host: "127.0.0.1" });
const logger = (say, only) => ({ level: "trace", stream: { write: (line) => {
  const o = JSON.parse(line);
  if (only.test(o.msg)) say(`log ${o.level} ${o.msg} ${JSON.stringify({ path: o.path, reqId: o.reqId })}`);
} } });
/** Every hook of an app, saying where it is. */
const hooked = (app, name, say) => {
  for (const hook of ["onReady", "onListen", "preClose"]) app.addHook(hook, async () => { say(`${name} ${hook}`); });
  app.addHook("onClose", async (instance) => { say(`${name} onClose ${instance === app}`); });
};
/** A client from its opening to its end: what it was told, in order. */
const talk = (port, path, sends = [], options = {}) => new Promise((resolve) => {
  const heard = [];
  const socket = new WebSocket(`ws://127.0.0.1:${port}${path}`, options.protocols ?? [], { headers: options.headers });
  let left = sends.length;
  socket.on("open", () => { heard.push(`open ${socket.protocol}`); sends.forEach((text) => socket.send(text)); });
  socket.on("message", (data, binary) => { heard.push(`${binary ? "binary" : "text"} ${data}`); if (--left === 0) socket.close(4001, "enough"); });
  socket.on("error", (e) => heard.push(`error ${e.message}`));
  socket.on("close", (code, reason) => { heard.push(`close ${code} ${reason}`); resolve(heard.join("; ")); });
});

const scenes = {
  async "plugins load in turn"(say) {
    const app = Fastify();
    app.addHook("onRegister", (scope, options) => { say(`registering ${options.prefix ?? "-"} ${scope.prefix || "/"}`); });
    app.addHook("onRoute", (route) => { say(`route ${route.method} ${route.url} ${route.routePath} ${route.prefix || "-"}`); });
    app.register(async (one) => {
      say("one starts");
      one.register(async (deep) => { say(`deep ${deep.prefix}`); deep.get("/x", async () => "x"); }, { prefix: "/deep" });
      one.after((e) => { say(`after deep ${told(e)}`); });
      await turn();
      say("one ends");
    }, { prefix: "/one" });
    app.register(fp(async (same) => { say(`shared ${same === app}`); }, { name: "shared" }));
    app.after(() => { say("after shared"); });
    app.register(async (two) => { say(`two ${two.prefix || "/"}`); two.get("/", async () => "two"); });
    say("declared");
    say(await outcome(app.ready()));
    say(await outcome(app.ready()));
    say(String(app.hasRoute({ method: "GET", url: "/one/deep/x" })));
    say(String(app.hasRoute({ method: "POST", url: "/one/deep/x" })));
  },
  async "an awaited plugin loads now"(say) {
    const app = Fastify();
    app.register(async () => { say("zero"); });
    await app.register(async (one) => { say("one"); one.register(async () => { say("inner"); }); });
    say("here");
    app.get("/a", async () => "a");
    await app.register(async () => { say("two"); });
    say((await app.inject("/a")).body);
  },
  async "a plugin that fails"(say) {
    const app = Fastify();
    app.register(async () => { throw Object.assign(new Error("no database"), { code: "E_DB" }); });
    app.register(async () => { say("never"); });
    app.addHook("onClose", async () => { say("onClose"); });
    say(await outcome(app.ready()));
    say(await outcome(app.ready()));
    say(await outcome(app.inject("/")));
    say(await outcome(app.listen({ port: 0, host: "127.0.0.1" })));
    say(await outcome(app.close()));
  },
  async "a plugin that fails, forgiven"(say) {
    const app = Fastify();
    app.register(async () => { throw new Error("no database"); });
    app.after((e) => { say(`after ${told(e)}`); });
    app.register(async () => { say("goes on"); });
    say(await outcome(app.ready()));
    say(String((await app.inject("/")).statusCode));
  },
  async "an awaited plugin that fails"(say) {
    const app = Fastify();
    say(await outcome((async () => { await app.register(async () => { throw new Error("no database"); }); })()));
    say(await outcome(app.ready()));
  },
  async "a plugin that never ends"(say) {
    const app = Fastify({ pluginTimeout: 40 });
    app.register(fp(() => new Promise(() => {}), { name: "stuck" }));
    const e = await app.ready().catch((error) => error);
    say(`${e.code} ${e.message.split("\n")[0]}`);
  },
  async "a hook that never ends"(say) {
    const app = Fastify({ pluginTimeout: 40 });
    app.addHook("onReady", () => new Promise(() => {}));
    say(await outcome(app.ready()));
  },
  async "a ready hook that fails"(say) {
    const app = Fastify();
    app.addHook("onReady", async () => { say("one"); throw new Error("not ready"); });
    app.addHook("onReady", async () => { say("two"); });
    say(await outcome(app.ready()));
    say(await outcome(app.inject("/")));
  },
  async "declared wrong"(say) {
    const handler = async () => 1;
    const wrong = [
      (app) => { app.get("/a", handler); app.get("/a", handler); },
      (app) => { app.get("/a", handler); app.get("/a/", handler); },
      (app) => { app.get("/a/:x", handler); app.get("/a/:y", handler); },
      (app) => { app.get("a", handler); },
      (app) => { app.get("/*/a", handler); },
      (app) => { app.route({ method: "BREW", url: "/a", handler }); },
      (app) => { app.route({ method: ["GET", "BREW"], url: "/a", handler }); },
      (app) => { app.route({ method: "GET", url: "/a" }); },
      (app) => { app.route({ method: "GET", url: "/a", bodyLimit: -1, handler }); },
      (app) => { app.setNotFoundHandler(handler); app.setNotFoundHandler(handler); },
      (app) => { app.decorateRequest("a", null); app.decorateRequest("a", null); },
      (app) => { app.addContentTypeParser("text/x", async () => 1); app.addContentTypeParser("text/x", async () => 1); },
      (app) => { app.addContentTypeParser("", async () => 1); },
      (app) => { app.addContentTypeParser("text/plain", async () => 1); },
      (app) => { app.register(async (a) => { a.setNotFoundHandler(handler); a.setNotFoundHandler(handler); }, { prefix: "/a" }); },
      (app) => { app.setNotFoundHandler(handler); app.register(async (a) => { a.setNotFoundHandler(handler); }, { prefix: "/a" }); },
      (app) => { app.setNotFoundHandler(handler); app.register(async (a) => { a.setNotFoundHandler(handler); }); }
    ];
    for (const [i, f] of wrong.entries()) {
      const app = Fastify();
      const at = thrown(() => f(app));
      say(`${i} ${at === "fine" ? await outcome(app.ready()) : at}`);
    }
  },
  async "too late"(say) {
    const app = Fastify();
    await app.ready();
    const handler = async () => 1;
    say(thrown(() => app.get("/late", handler)));
    say(thrown(() => app.addHook("onRequest", async () => {})));
    say(thrown(() => app.addHook("onClose", async () => {})));
    say(thrown(() => app.setErrorHandler(() => {})));
    say(thrown(() => app.setNotFoundHandler(() => {})));
    say(thrown(() => app.setReplySerializer(() => "")));
    say(thrown(() => app.decorateRequest("late", null)));
    say(thrown(() => app.addContentTypeParser("text/late", handler)));
    say(thrown(() => app.removeContentTypeParser("text/late")));
    say(thrown(() => app.removeAllContentTypeParsers()));
    say(thrown(() => app.register(async () => {})));
  },
  async "every hook of a life"(say) {
    const app = Fastify();
    hooked(app, "root", say);
    app.register(async (a) => { hooked(a, "a", say); a.register(async (b) => { hooked(b, "b", say); }); });
    app.register(fp(async (same) => { hooked(same, "shared", say); }));
    app.server.on("listening", () => { say("listening"); });
    app.server.on("close", () => { say("closed"); });
    await local(app);
    say("listen answered");
    await turn();
    await turn();
    const first = app.close();
    say(String(await outcome(first)));
    say(String(await outcome(app.close())));
  },
  async "a listen hook that fails"(say) {
    const app = Fastify({ logger: logger(say, /^(?!Server listening)/) });
    app.addHook("onListen", async () => { say("one"); throw new Error("listened badly"); });
    app.addHook("onListen", async () => { say("two"); });
    await local(app);
    await turn();
    await app.close();
  },
  async "close hooks that fail"(say) {
    const app = Fastify();
    app.addHook("onClose", async () => { say("first"); throw new Error("first fails"); });
    app.addHook("onClose", async () => { say("second"); });
    app.addHook("onClose", async () => { say("third"); throw new Error("third fails"); });
    await app.ready();
    say(await outcome(app.close()));
  },
  async "closed before it started"(say) {
    const app = Fastify();
    hooked(app, "root", say);
    app.register(async () => { say("plugin"); });
    say(await outcome(app.close()));
    say(await outcome(app.ready()));
    say(await outcome(app.inject("/")));
    // Closed without ever having listened, it still can.
    say(await outcome(local(app)));
    app.server.close();
  },
  async "listening twice"(say) {
    const app = Fastify();
    const address = await local(app);
    say(String(address === `http://127.0.0.1:${app.server.address().port}` && app.listeningOrigin === address));
    say(await outcome(local(app)));
    const other = Fastify();
    const e = await other.listen({ port: app.server.address().port, host: "127.0.0.1" }).catch((error) => error);
    say(`${e.name} ${e.code} ${e.syscall} ${e.message.replace(/\d+$/, "port")}`);
    say(await outcome(local(other)));
    await app.close();
    await other.close();
    say(await outcome(local(app)));
    say(await outcome(app.inject("/")));
  },
  async "a unix socket"(say) {
    const dir = mkdtempSync(`${tmpdir()}/fastify-oracle-`);
    const path = `${dir}/s`;
    const app = Fastify({ logger: logger((line) => { say(line.replace(dir, "")); }, /listening/) });
    app.get("/who", async (request) => ({ ip: request.ip ?? null, host: request.hostname ?? null }));
    say((await app.listen({ path })).replace(dir, ""));
    say(app.listeningOrigin.replace(dir, ""));
    const socket = net.connect(path);
    const chunks = [];
    socket.on("data", (c) => chunks.push(c));
    socket.write(get("/who", "Connection: close\r\n"));
    await once(socket, "close");
    say(undated(Buffer.concat(chunks).toString()));
    await app.close();
    say(String(existsSync(path)));
    rmSync(dir, { recursive: true });
  },
  async "closing waits for the answers"(say) {
    const app = Fastify();
    const [arrived, answer] = [deferred(), deferred()];
    app.get("/slow", async () => { arrived.resolve(); return answer.promise; });
    app.get("/quick", async () => "quick");
    app.addHook("preClose", async () => { say("preClose"); });
    app.addHook("onClose", async () => { say("onClose"); });
    await local(app);
    const { port } = app.server.address();
    const idle = net.connect(port, "127.0.0.1");
    idle.write(get("/quick"));
    await once(idle, "data");
    const gone = once(idle.resume(), "close");
    const slow = exchange(port, get("/slow") + get("/quick", "Connection: close\r\n"));
    await arrived.promise;
    const closing = app.close();
    await gone;
    say("the idle one is gone");
    answer.resolve("at last");
    say(await slow);
    say(await outcome(closing));
  },
  async "asked while closing"(say) {
    const app = Fastify();
    app.get("/", async () => "yes");
    const [entered, leave] = [deferred(), deferred()];
    app.addHook("preClose", async () => { entered.resolve(); await leave.promise; });
    await local(app);
    const { port } = app.server.address();
    const closing = app.close();
    await entered.promise;
    say(await exchange(port, get("/", "Connection: close\r\n")));
    say(await exchange(port, get("/none")));
    leave.resolve();
    await closing;
  },
  async "inject takes its turn"(say) {
    const app = Fastify();
    app.get("/:n", async (request) => { say(`handler ${request.params.n}`); return request.params.n; });
    const one = app.inject("/1");
    say("asked");
    const two = app.inject("/2");
    app.get("/declared/after", async () => "too");
    say((await two).body);
    say((await one).body);
    say((await app.inject("/declared/after")).body);
  },
  async "inject says who asks"(say) {
    const app = Fastify();
    app.addContentTypeParser("*", (_request, payload, done) => { let text = ""; payload.on("data", (c) => { text += c; }).on("end", () => done(null, text)); });
    app.all("/x", async (request) => ({ method: request.method, url: request.url, query: request.query, headers: request.headers, ip: request.ip, host: request.hostname, body: request.body ?? null }));
    const ask = async (options) => { say((await app.inject(options)).body); };
    await ask("/x");
    await ask({ url: "/x?a=1", query: { b: "2 3", c: "ñ&" } });
    await ask({ url: "/x", cookies: { a: "1", b: "a b;" }, headers: { cookie: "z=0" } });
    await ask({ url: "/x", cookies: { a: "1" } });
    await ask({ url: "http://example.com:8080/x?q=1" });
    await ask({ url: "http://example.com/x" });
    await ask({ url: "/x", authority: "me.example", remoteAddress: "10.1.2.3" });
    await ask({ url: "/x", headers: { host: "mine", "User-Agent": "test", "X-Number": 3 } });
    await ask({ method: "POST", url: "/x", payload: { a: "ñ" } });
    await ask({ method: "POST", url: "/x", payload: "plain", headers: { "content-type": "text/x" } });
    await ask({ method: "POST", url: "/x", payload: Buffer.from("bytes"), headers: { "content-type": "a/b", "content-length": "5" } });
    await ask({ method: "POST", url: "/x", payload: Readable.from([Buffer.from("one "), Buffer.from("two")]), headers: { "content-type": "a/b" } });
    await ask({ method: "PUT", url: "/x", payload: "" , headers: { "content-type": "a/b" } });
  },
  async "a client that leaves"(say) {
    const app = Fastify();
    const [started, over] = [deferred(), deferred()];
    app.addHook("onRequestAbort", async (request) => { say(`aborted ${request.url}`); over.resolve(); });
    app.addHook("onRequest", async (request) => { say(`request ${request.url}`); started.resolve(); });
    app.addHook("onResponse", async () => { say("response"); });
    app.post("/up", async () => "never");
    await local(app);
    const socket = net.connect(app.server.address().port, "127.0.0.1");
    socket.write("POST /up HTTP/1.1\r\nHost: a\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\n12");
    await started.promise;
    await turn();
    socket.destroy();
    await over.promise;
    await app.close();
  },
  async "a connection that stays silent"(say) {
    const app = Fastify({ connectionTimeout: 40 });
    app.addHook("onTimeout", async (request) => { say(`timeout ${request.url}`); });
    app.get("/never", () => {});
    await local(app);
    say(await exchange(app.server.address().port, get("/never")));
    await app.close();
  },
  async "a reply taken over"(say) {
    const app = Fastify();
    app.addHook("onSend", async () => { say("onSend"); });
    app.addHook("onResponse", async (_request, reply) => { say(`onResponse ${reply.sent}`); });
    app.get("/raw", async (_request, reply) => {
      reply.header("x-lost", "1");
      reply.hijack();
      say(`sent ${reply.sent}`);
      reply.raw.writeHead(202, { "X-Raw": "1", Connection: "close" });
      reply.raw.end("by hand");
    });
    app.get("/early", { onRequest: async (_request, reply) => { reply.hijack(); reply.raw.setHeader("Connection", "close"); reply.raw.end("early"); } }, async () => { say("not here"); });
    app.get("/fails", async (_request, reply) => { reply.hijack(); reply.raw.setHeader("Connection", "close"); reply.raw.end("before"); throw new Error("after the hijack"); });
    await local(app);
    const { port } = app.server.address();
    for (const path of ["/raw", "/early", "/fails"]) say(await exchange(port, get(path)));
    await app.close();
  },
  async "websocket handshakes"(say) {
    const app = Fastify({ logger: logger(say, /websocket|refused|broken|function/) });
    await app.register(websocketPlugin, { options: { maxPayload: 64 } });
    app.addHook("onRequest", async (request, reply) => {
      say(`onRequest ${request.url} ws=${request.ws}`);
      if (request.url === "/denied") return reply.code(401).send({ error: "who" });
      if (request.url === "/refused") throw Object.assign(new Error("refused"), { statusCode: 403 });
    });
    app.addHook("onResponse", async (request, reply) => { say(`onResponse ${request.url} ${reply.statusCode} ws=${request.ws}`); });
    app.get("/echo", { websocket: true }, (socket) => { socket.on("message", (data) => socket.send(`you said ${data}`)); });
    app.get("/denied", { websocket: true }, () => { say("not here"); });
    app.get("/refused", { websocket: true }, () => { say("not here"); });
    app.get("/plain", async () => "plain");
    app.route({ method: "GET", url: "/both", handler: async () => "both", wsHandler: (socket) => { socket.close(4002, "socket"); } });
    await local(app);
    const { port } = app.server.address();
    const close = "Connection: close\r\n";
    for (const text of [get("/echo", close), get("/echo", close).replace("GET", "HEAD"), get("/both", close), get("/plain", close), upgrade("/denied"), upgrade("/refused"), upgrade("/missing"), upgrade("/echo").replace("Version: 13", "Version: 7"), upgrade("/echo").replace("dGhl", "")]) {
      say(await exchange(port, text));
      await turn();
    }
    for (const path of ["/echo", "/plain", "/both"]) { say(await talk(port, path, path === "/echo" ? ["hi"] : [])); await turn(); }
    await app.close();
  },
  async "websocket conversations"(say) {
    // Which end hears first that both closed is chance: the server's side is told at the end.
    const server = [];
    const app = Fastify({ logger: logger(say, /websocket|broken|size/) });
    app.register(websocketPlugin, { options: { maxPayload: 64 } });
    app.register(async (scope) => {
      scope.addHook("preHandler", async (request) => { request.who = request.headers["x-who"] ?? "nobody"; });
      scope.get("/echo/:room", { websocket: true }, (socket, request) => {
        socket.send(`${request.who} in ${request.params.room} q=${request.query.q} ${request.ws}`);
        socket.on("message", (data, binary) => socket.send(data, { binary }));
        socket.on("close", (code, reason) => { server.push(`server close ${code} ${reason}`); });
      });
      scope.get("/leaves", { websocket: true }, async (socket) => { socket.close(1008, "go"); });
      scope.get("/breaks", { websocket: true }, async () => { await turn(); throw new Error("broken"); });
      scope.get("/plain", async () => "plain");
    }, { prefix: "/s" });
    await local(app);
    const { port } = app.server.address();
    say(await talk(port, "/s/echo/one?q=1", ["hi", Buffer.from("raw"), "ñ"], { headers: { "x-who": "me" } }));
    await turn();
    say(await talk(port, "/s/echo/%C3%B1", ["x".repeat(65)]));
    say(await talk(port, "/s/leaves"));
    say(await talk(port, "/s/breaks"));
    say(await talk(port, "/s/plain"));
    say(await talk(port, "/s/none"));
    await turn();
    const opened = new WebSocket(`ws://127.0.0.1:${port}/s/echo/last`);
    await once(opened, "message");
    say(`clients ${app.websocketServer.clients.size}`);
    const over = once(app.websocketServer, "close");
    const closing = app.close();
    const [code] = await once(opened, "close");
    say(`client close ${code}`);
    await over;
    say(await outcome(closing));
    server.forEach(say);
  },
  async "websocket routes declared wrong"(say) {
    const wrong = [
      (scope) => { scope.route({ method: "POST", url: "/a", websocket: true, handler: () => {} }); },
      (scope) => { scope.route({ method: ["GET", "HEAD"], url: "/a", websocket: true, handler: () => {} }); },
      (scope) => { scope.route({ method: "GET", url: "/a", websocket: true }); }
    ];
    for (const f of wrong) { const app = Fastify(); await app.register(websocketPlugin); say(thrown(() => f(app))); }
  }
};

const golden = {};
for (const [name, scene] of Object.entries(scenes)) {
  if (process.argv[2] && !name.includes(process.argv[2])) continue;
  const lines = [];
  await scene((line) => { lines.push(String(line)); if (process.argv[3]) console.log(line); });
  golden[name] = lines;
}
if (process.argv[2]) console.log(golden);
else writeFileSync(`${here}/../golden/lifecycle.json`, `${JSON.stringify(golden, null, 1)}\n`);
