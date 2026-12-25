// Named scenarios over real sockets, run against node:http. net_test.rs runs the same ones by name and compares the log.
import http from "node:http";
import net from "node:net";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";

const out = {};
const dir = mkdtempSync(`${tmpdir()}/rt-http-`);
const err = (e) => (e ? `${e.name}/${e.code ?? "-"}/${e.message}` : "ok");
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const listen = (s, ...at) => new Promise((r) => s.listen(...at, r));
const clean = (s) => s.replace(/:\d{4,5}/g, ":PORT").replaceAll(dir, "$DIR").replace(/Date: [^\r]* GMT/, "Date: D").replace(/port":\d+/g, 'port":0');

async function scenario(name, f) {
  const log = [];
  await f((line) => log.push(clean(String(line))));
  out[name] = log;
}
/** One exchange: status, headers without the date, body, and what the socket did. */
function ask(options, body) {
  return new Promise((resolve) => {
    const req = http.request(options);
    let text = "";
    req.on("error", (e) => resolve({ error: err(e), reused: req.reusedSocket }));
    req.on("response", (res) => {
      res.on("data", (c) => (text += c));
      res.on("end", () => { const { date, ...headers } = res.headers; resolve({ status: res.statusCode, headers, text, reused: req.reusedSocket }); });
    });
    req.end(body);
  });
}
/** Everything a server sends for these bytes. */
const raw = (port, text, after = 0) => new Promise((resolve) => {
  let got = "";
  const s = net.connect(port, "127.0.0.1", async () => { for (const t of [text].flat()) { s.write(t); if (after) await wait(after); } });
  s.on("data", (c) => (got += c)); s.on("close", () => resolve(got)); s.on("error", () => {});
});

await scenario("keep alive", async (log) => {
  let connections = 0;
  const server = http.createServer((req, res) => { req.resume(); res.setHeader("X-Path", req.url); req.on("end", () => res.end("body")); });
  server.on("connection", () => connections++);
  await listen(server, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: server.address().port };
  const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
  for (let i = 0; i < 3; i++) log(JSON.stringify(await ask({ ...at, agent, path: `/${i}`, method: i === 1 ? "POST" : "GET" }, i === 1 ? "sent" : undefined)));
  log(JSON.stringify(await Promise.all([1, 2, 3].map((i) => ask({ ...at, agent, path: `/p${i}` })))));
  log(connections);
  const [a, b] = [await ask({ ...at, agent: false }), await ask({ ...at, agent: false })];
  log(JSON.stringify([a, b])); log(connections);
  log(JSON.stringify([await ask(at), await ask(at)])); log(connections);
  agent.destroy(); http.globalAgent.destroy();
  const closed = new Promise((r) => server.close(r));
  await closed; log("closed");
});

await scenario("the server hints how long it waits", async (log) => {
  let connections = 0;
  const server = http.createServer({ keepAliveTimeout: 1000 }, (req, res) => res.end("x"));
  server.on("connection", () => connections++);
  await listen(server, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: server.address().port, agent: new http.Agent({ keepAlive: true }) };
  for (let i = 0; i < 2; i++) { log(JSON.stringify(await ask(at))); await wait(20); }
  log(connections); server.close();
});

await scenario("idle connections close", async (log) => {
  const server = http.createServer({ keepAliveTimeout: 100, keepAliveTimeoutBuffer: 0 }, (req, res) => res.end("x"));
  await listen(server, 0, "127.0.0.1");
  const got = await raw(server.address().port, "GET / HTTP/1.1\r\nHost: h\r\n\r\n");
  log(got); server.close();
});

await scenario("unix socket", async (log) => {
  const server = http.createServer((req, res) => { log(`${req.url} ${JSON.stringify(req.headers)} ${req.socket.remoteAddress}`); res.end("over unix"); });
  const path = `${dir}/a.sock`;
  await listen(server, path);
  log(JSON.stringify(server.address()));
  log(JSON.stringify(await ask({ socketPath: path, path: "/v1/x", agent: false })));
  log(JSON.stringify(await ask({ socketPath: path, path: "/v1/y", headers: { Host: "docker" }, agent: false })));
  await new Promise((r) => server.close(r));
  log(JSON.stringify(await ask({ socketPath: path, agent: false })));
  log(JSON.stringify(await ask({ socketPath: `${dir}/none.sock` })));
});

await scenario("refused and hung up", async (log) => {
  const s = net.createServer((c) => c.once("data", () => c.destroy()));
  await listen(s, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: s.address().port, agent: false };
  log(JSON.stringify(await ask(at)));
  await new Promise((r) => s.close(r));
  log(JSON.stringify(await ask(at)));
  const cut = net.createServer((c) => { c.on("error", () => {}); c.once("data", () => c.end("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf")); });
  await listen(cut, 0, "127.0.0.1");
  await new Promise((done) => {
    const req = http.get({ host: "127.0.0.1", port: cut.address().port, agent: false }, (res) => {
      res.on("data", (c) => log(`data ${c}`)); res.on("aborted", () => log("aborted")); res.on("error", (e) => log(`error ${err(e)} ${res.complete}`)); res.on("end", () => log("end")); res.on("close", done);
    });
    req.on("error", (e) => log(`request ${err(e)}`)); req.on("close", () => log("request closed"));
  });
  cut.close();
});

await scenario("a socket kept alive that the server closed", async (log) => {
  const s = net.createServer((c) => { c.on("error", () => {}); let n = 0; c.on("data", () => (n++ === 0 ? c.write("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx") : c.destroy())); });
  await listen(s, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: s.address().port, agent: new http.Agent({ keepAlive: true }) };
  log(JSON.stringify(await ask(at))); await wait(10); log(JSON.stringify(await ask(at)));
  s.close();
});

await scenario("client timeouts", async (log) => {
  const server = http.createServer((req, res) => { if (req.url === "/half") res.write("part"); });
  await listen(server, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: server.address().port };
  const run = (options, set) => new Promise((done) => {
    const req = http.request({ ...at, agent: false, ...options });
    req.on("timeout", () => { log(`timeout destroyed=${req.destroyed}`); req.destroy(new Error("request timed out")); });
    req.on("error", (e) => log(`error ${err(e)}`)); req.on("close", () => { log("close"); done(); });
    req.on("response", (res) => { log(`response ${res.statusCode}`); res.on("timeout", () => log("response timeout")); res.on("error", (e) => log(`body ${err(e)}`)); res.resume(); });
    set?.(req); req.end();
  });
  await run({ timeout: 40 });
  await run({}, (req) => req.setTimeout(40, () => log("callback")));
  await run({ path: "/half", timeout: 40 });
  await run({ signal: AbortSignal.timeout(40) });
  const c = new AbortController(); setTimeout(() => c.abort(new Error("why")), 20);
  await run({ signal: c.signal });
  await run({ signal: AbortSignal.abort() });
  server.closeAllConnections(); server.close();
});

await scenario("server timeouts", async (log) => {
  const server = http.createServer({ requestTimeout: 0, headersTimeout: 60, connectionsCheckingInterval: 20 }, (req, res) => { log(`request ${req.url}`); req.resume(); });
  await listen(server, 0, "127.0.0.1");
  log(await raw(server.address().port, "GET / HTTP/1.1\r\nHost:"));
  const slow = http.createServer({ requestTimeout: 60, connectionsCheckingInterval: 20 }, (req, res) => { log(`request ${req.url}`); req.on("error", (e) => log(err(e))); req.resume(); });
  await listen(slow, 0, "127.0.0.1");
  log(await raw(slow.address().port, "POST /slow HTTP/1.1\r\nHost: h\r\nContent-Length: 10\r\n\r\nabc"));
  const idle = http.createServer(() => {}); idle.setTimeout(40);
  await listen(idle, 0, "127.0.0.1");
  log(JSON.stringify(await raw(idle.address().port, "GET / HTTP/1.1\r\nHost: h\r\n\r\n")));
  const told = http.createServer((req, res) => res.on("timeout", () => { log("response timeout"); res.end("late"); })); told.setTimeout(40, () => log("server timeout"));
  await listen(told, 0, "127.0.0.1");
  log(await raw(told.address().port, "GET / HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n"));
  for (const s of [server, slow, idle, told]) s.close();
});

await scenario("closing a server", async (log) => {
  let late;
  const server = http.createServer((req, res) => { if (req.url === "/late") { late = res; } else res.end("x"); });
  await listen(server, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: server.address().port };
  const agent = new http.Agent({ keepAlive: true });
  log(JSON.stringify(await ask({ ...at, agent })));
  const busy = ask({ ...at, agent, path: "/late" });
  while (!late) await wait(5);
  const fresh = raw(at.port, []);
  await wait(20);
  const closed = new Promise((r) => server.close((e) => { log(`closed ${err(e)}`); r(); }));
  log(`listening ${server.listening}`);
  late.end("done"); log(JSON.stringify(await busy));
  await wait(20); server.closeIdleConnections(); log(`left ${await new Promise((r) => server.getConnections((_, n) => r(n)))}`);
  server.closeAllConnections(); await fresh; await closed;
  await new Promise((r) => server.close((e) => { log(`again ${err(e)}`); r(); }));
  const taken = http.createServer(); await listen(taken, 0, "127.0.0.1");
  const second = http.createServer(); await new Promise((r) => { second.on("error", (e) => { log(err(e)); r(); }); second.listen(taken.address().port, "127.0.0.1"); });
  taken.close(); agent.destroy();
});

await scenario("upgrade", async (log) => {
  const server = http.createServer((req, res) => res.end("plain"));
  server.on("upgrade", (req, socket, head) => {
    log(`upgrade ${req.url} ${req.headers.upgrade} head=${head}`);
    if (req.url === "/no") return void socket.end("HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno");
    socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: echo\r\nConnection: Upgrade\r\n\r\nfirst");
    socket.on("data", (c) => socket.write(`echo ${c}`)); socket.on("end", () => { log("server end"); socket.end(); });
  });
  await listen(server, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: server.address().port, headers: { Connection: "Upgrade", Upgrade: "echo" } };
  await new Promise((done) => {
    const req = http.request(at);
    req.on("upgrade", (res, socket, head) => {
      log(`upgraded ${res.statusCode} ${JSON.stringify(res.headers)} head=${head}`);
      socket.on("data", (c) => { log(`data ${c}`); socket.end(); }); socket.on("close", (e) => { log(`closed ${e}`); done(); }); socket.write("hi");
    });
    req.on("close", () => log("request close")); req.end();
  });
  await new Promise((done) => {
    const req = http.request({ ...at, path: "/no" });
    req.on("upgrade", () => log("upgraded?")); req.on("response", (res) => { log(`response ${res.statusCode}`); res.resume(); res.on("end", done); }); req.end();
  });
  server.close(); http.globalAgent.destroy();
});

await scenario("piped bodies", async (log) => {
  const server = http.createServer((req, res) => { res.writeHead(200, { "X-Length": req.headers["content-length"] ?? req.headers["transfer-encoding"] }); req.pipe(res); });
  await listen(server, 0, "127.0.0.1");
  const at = { host: "127.0.0.1", port: server.address().port, method: "POST", agent: false };
  for (const [size, headers] of [[3_000_000, {}], [200_000, { "Content-Length": 200_000 }], [0, {}]]) {
    const r = await ask({ ...at, headers }, "z".repeat(size));
    log(`${r.status} ${r.headers["x-length"]} ${r.text.length}`);
  }
  server.close();
});

writeFileSync(new URL("../golden/http-net.json", import.meta.url), JSON.stringify(out, null, 1) + "\n");
rmSync(dir, { recursive: true, force: true });
process.exit();
