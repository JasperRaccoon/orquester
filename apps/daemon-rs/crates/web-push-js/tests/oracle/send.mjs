// What web-push sends and what it makes of the answer, over real connections to servers of its own on 127.0.0.1:
// `node send.mjs > ../golden/send.json`. A run of the package, never its source: it is MPL-2.0.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import https from "node:https";
import { createRequire } from "node:module";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
if (!process.env.PUSH_CERTS) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "push-"));
  try {
    execFileSync("bash", [new URL("certs.sh", import.meta.url).pathname, dir]);
    execFileSync(process.execPath, [new URL(import.meta.url).pathname], { stdio: "inherit", env: { ...process.env, PUSH_CERTS: dir, NODE_EXTRA_CA_CERTS: `${dir}/cert.pem`, NODE_NO_WARNINGS: "1" } });
  } finally { fs.rmSync(dir, { recursive: true }); }
  process.exit();
}
const push = require("web-push");
const read = (f) => fs.readFileSync(`${process.env.PUSH_CERTS}/${f}.pem`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Plays a list: a text (one byte a character) is written, a number is waited, "END", "RESET" and "HOLD" say how it stops.
const play = async (s, steps) => {
  for (const step of steps) {
    if (step === "HOLD") return;
    if (step === "RESET") return s.destroy();
    if (typeof step === "number") await sleep(step);
    else if (step !== "END") s.write(Buffer.from(step, "latin1"));
  }
  if (steps.at(-1) !== "KEEP") s.end();
};
let steps, seen, connections = 0;
const whole = (b) => {
  const end = b.indexOf("\r\n\r\n");
  if (end < 0) return null;
  const head = b.subarray(0, end + 4).toString("latin1");
  const size = end + 4 + Number(/content-length: (\d+)/i.exec(head)?.[1] ?? 0);
  return b.length < size ? null : [head, b.subarray(end + 4)];
};
const serve = (s, on) => {
  let b = Buffer.alloc(0);
  s.on("error", () => {});
  s.on("data", (d) => {
    b = Buffer.concat([b, d]);
    const all = whole(b);
    if (!all) return;
    b = Buffer.alloc(0);
    on(all);
  });
};
const server = tls.createServer({ key: read("key"), cert: read("cert") }, (s) => {
  const n = ++connections;
  serve(s, ([head, body]) => {
    seen.push([n, head, body.length]);
    const keep = steps.at(-1) === "KEEP";
    play(s, keep ? steps.slice(0, -1).concat("HOLD") : steps);
  });
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const port = String(server.address().port);
const fill = (v) => JSON.parse(JSON.stringify(v).replaceAll("{PORT}", port));
const hide = (t) => t.replaceAll(port, "{PORT}").replace(/t=[\w-]+\.[\w-]+\.[\w-]+/, "t=<jwt>");

const receiver = require("node:crypto").createECDH("prime256v1"); receiver.setPrivateKey(Buffer.alloc(32, 9));
const app = require("node:crypto").createECDH("prime256v1"); app.setPrivateKey(Buffer.alloc(32, 7));
const keys = { p256dh: receiver.getPublicKey("base64url"), auth: "juarI8x__VnHvsOgfeAPHg" };
const vapidDetails = { subject: "mailto:orquester@example.com", publicKey: app.getPublicKey("base64url"), privateKey: app.getPrivateKey("base64url") };

// [what it is, endpoint, payload, options, the server's list, answer, requests seen].
const rows = [];
const run = async (what, endpoint, payload, options, reply = []) => {
  [steps, seen] = [reply, []];
  const from = connections;
  const o = fill(options);
  if (o.agent) o.agent = new https.Agent();
  if (o.vapidDetails) o.vapidDetails = vapidDetails;
  const sent = push.sendNotification({ endpoint: fill(endpoint), keys }, payload, o).then(
    (r) => ({ ok: r }),
    (e) => ({ error: [e.name, e.message, e.code ?? null, e.statusCode === undefined ? null : { statusCode: e.statusCode, headers: e.headers, body: e.body, endpoint: e.endpoint }] }));
  const answer = await Promise.race([sent, sleep(1000).then(() => "pending")]);
  // Or the next one may go on a connection the server is closing.
  if (reply.at(-1) !== "KEEP") https.globalAgent.destroy();
  rows.push([what, endpoint, payload, options, reply, JSON.parse(hide(JSON.stringify(answer))), seen.map(([n, h, b]) => [n - from, hide(h), b])]);
};
const R = (status, body = "", headers = "") => `HTTP/1.1 ${status} X\r\n${headers}Content-Length: ${body.length}\r\n\r\n${body}`;
const E = "https://localhost:{PORT}/a/b?c=d#e", D = { vapidDetails: true };

await run("as the daemon does", E, "hello", D, [R(201, "", "Location: /x\r\nSet-Cookie: a\r\nSet-Cookie: b\r\nX-A: 1\r\nx-a: 2\r\n"), "END"]);
await run("no payload", E, null, {}, [R(200, "ok"), "END"]);
for (const s of [200, 204, 206, 299, 300, 301, 307, 400, 404, 410, 413, 429, 500, 503]) await run(`${s}`, E, null, {}, [s === 204 ? "HTTP/1.1 204 X\r\n\r\n" : R(s, "why"), "END"]);
await run("chunked", E, null, {}, ["HTTP/1.1 410 Gone\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n", 50, "2\r\nde\r\n0\r\n\r\n", "END"]);
await run("up to the end", E, null, {}, ["HTTP/1.1 200 OK\r\n\r\nabc", 50, "def", "END"]);
await run("a character cut in two", E, null, {}, ["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\na\u00c3", 50, "\u00a9\u00c3\u00a9", "END"]);
await run("kept open", E, null, {}, [R(201), "KEEP"]);
await run("on the same connection", E, "x", {}, [R(201), "END"]);
await run("own agent", E, null, { agent: true }, [R(201), "KEEP"]);
await run("options", E, "x", { TTL: 5, urgency: "very-low", topic: "t-1", headers: { "X-B": "é", Accept: "x" } }, [R(201), "END"]);
await run("another host", E, "x", { headers: { host: "push.x" } }, [R(201), "END"]);
await run("a host the certificate is not for", E, "x", { headers: { host: "h" } }, [R(201), "END"]);
await run("user and password", "https://u:p@localhost:{PORT}", null, {}, [R(201), "END"]);
await run("http is https", "http://127.0.0.1:{PORT}/x", null, {}, [R(201), "END"]);
await run("escapes", "https://localhost:{PORT}/a b?é='", null, {}, [R(201), "END"]);
await run("closed before the answer", E, null, {}, ["RESET"]);
await run("no http", E, null, {}, ["zzz\r\n\r\n", "END"]);
await run("cut short", E, null, {}, ["HTTP/1.1 201 X\r\nContent-Length: 10\r\n\r\nabc", "END"]);
await run("cut short, with a timeout", E, null, { timeout: 200 }, ["HTTP/1.1 201 X\r\nContent-Length: 10\r\n\r\nabc", "END"]);
await run("timeout", E, null, { timeout: 100 }, ["HOLD"]);
await run("timeout in the body", E, null, { timeout: 100 }, ["HTTP/1.1 201 X\r\nContent-Length: 10\r\n\r\nabc", "HOLD"]);
await run("timeout kept", E, null, { timeout: 400 }, [50, R(201), "END"]);
await run("no such timeout", E, null, { timeout: -5 });
await run("refused", "https://127.0.0.1:1/", "x", {});
await run("no such port", "https://localhost:65536/", null, {});
await run("a path nobody can ask", "https://localhost:{PORT}/漢", null, {});
await run("a bad header", E, null, { headers: { "a b": "1" } });
await run("a bad header value", E, null, { headers: { a: "1\n" } });
await run("nowhere", "", null, {});
await run("a bad key", E, "x", { vapidDetails: true, topic: "é" });

process.stdout.write(`[\n${rows.map((r) => JSON.stringify(r)).join(",\n")}\n]\n`);
process.exit();
