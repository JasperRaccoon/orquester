// What fastify answers, on the wire and to `inject`, and what it logs: node http.mjs
import { writeFileSync } from "node:fs";
import net from "node:net";
import { apps, here } from "./apps.mjs";

const get = (path, more = "") => `GET ${path} HTTP/1.1\r\nHost: test.local:80\r\n${more}Connection: close\r\n\r\n`;
const send = (method, path, type, body, more = "") =>
  `${method} ${path} HTTP/1.1\r\nHost: test.local\r\n${type === null ? "" : `Content-Type: ${type}\r\n`}${more}${body === null ? "" : `Content-Length: ${Buffer.byteLength(body, "latin1")}\r\n`}Connection: close\r\n\r\n${body ?? ""}`;
const chunked = (path, type, ...chunks) =>
  `POST ${path} HTTP/1.1\r\nHost: test.local\r\nContent-Type: ${type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n${chunks.map((c) => `${c.length.toString(16)}\r\n${c}\r\n`).join("")}0\r\n\r\n`;
const utf8 = (text) => Buffer.from(text).toString("latin1");
const json = "application/json";

const replies = "object string html buffer null undefined number zero bool list empty stream stream-typed 204 204-body 304 304-body headers cookies header-again error error-422 error-status error-399 error-headers error-kept send-error type-error redirect redirect-301 redirect-code json-text json-object json-semicolon json-latin wrong-type wrong-number typed-null typed-buffer twice send-and-return hijack raw-end bad-code bad-header length serializer stream-fails call-not-found later get-headers"
  .split(" ").map((p) => `/${p}`);
const requests = {
  replies: [
    ...replies.map((p) => get(p)),
    ...replies.filter((p) => !["/hijack", "/raw-end", "/twice", "/stream-fails"].includes(p)).map((p) => get(p).replace("GET", "HEAD")),
    get("/none"), get("/none?q=1").replace("GET", "POST"), get("/object").replace("GET", "POST"), get("/object").replace("GET", "HEAD").replace("/object", "/none"),
    "GET /string HTTP/1.0\r\n\r\n",
    "GET /stream HTTP/1.0\r\n\r\n",
    "GET /string HTTP/1.1\r\nHost: a\r\n\r\nGET /object HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"
  ],
  requests: [
    ...["/", "/?a=1&a=2&b=&c&%C3%B1=%F0%9F%98%80&d=x+y&e=%zz&=5&f=1=2", "/;a=1", "/p/1", "/p/static", "/p/a%20b", "/p/a%2Fb", "/p/%25", "/p/%", "/p/%zz", "/p/%E0%A4%A", "/p/ab%C3%B1",
      "/p/12345678901234567890", "/p/123456789012345678901", "/p/%31%32%33%34%35%36%37%38%39%30%31%32%33%34%35%36%37%38%39%30", "/p/", "/p", "/p//", "/p/1/", "/p/1/sub/2", "/p/1/sub/fixed", "/p/1/sub/fixe",
      "/w/", "/w", "/w/a/b/c", "/w/known", "/w/known/", "/w/known/x", "/w/a%2Fb/%20?x=%2F", "/w/%zz", "/w/123456789012345678901234567890", "/case/path", "/Case/Path", "/slash", "/slash/",
      "/f/a.txt", "/f/a.b.c", "/f/a", "/at/08h30m", "/at/8h30m", utf8("/ñandú/1"), "/%C3%B1and%C3%BA/1", "/opt", "/opt/", "/opt/x", "/a/b", "/a%2Fb", "/a%252Fb", "//", "//p/1", "/./p/1", "/p/1#frag", "/p/1?x#frag", "/%2e%2e/x", "*", "/p/1?__proto__=1&constructor=2", "/w/%"].map((p) => get(p)),
    get("/p/7", "X-Forwarded-For: 1.2.3.4, 5.6.7.8\r\nX-Forwarded-Host: outer.example\r\nX-Forwarded-Proto: https\r\nRequest-Id: mine\r\n"),
    get("/many/1").replace("GET", "PUT"), get("/many/1").replace("GET", "DELETE"), get("/many/1").replace("GET", "OPTIONS"), get("/many/1"), get("/many/1").replace("GET", "TRACE"), get("/many/1").replace("GET", "PURGE"), get("/many/1").replace("GET", "QUERY"),
    send("POST", "/echo", json, '{"a":[1,{"b":null}]}'), send("POST", "/echo", json, ""), send("POST", "/echo", json, null), send("POST", "/echo", null, null), send("POST", "/echo", null, "raw"),
    send("POST", "/echo", json, "{"), send("POST", "/echo", json, "nope"), send("POST", "/echo", json, '{"a":1,}'), send("POST", "/echo", json, '"text"'), send("POST", "/echo", json, "null"), send("POST", "/echo", json, "5"),
    send("POST", "/echo", json, '{"__proto__":{"x":1}}'), send("POST", "/echo", json, '{"constructor":{"prototype":{}}}'), send("POST", "/echo", json, '{"constructor":1}'), send("POST", "/echo", json, "\xef\xbb\xbf{}"),
    send("POST", "/echo", json, utf8('{"ñ":"😀"}')), send("POST", "/echo", json, '"\xff"'), send("POST", "/echo", "application/json; charset=utf-8", "[1]"), send("POST", "/echo", "Application/JSON", "[1]"), send("POST", "/echo", "application/vnd.api+json", "[1]"),
    send("POST", "/echo", "application/json-patch", "[1]"), send("POST", "/echo", "json", "[1]"), send("POST", "/echo", ";", "x"), send("POST", "/echo", "", "x"), send("POST", "/echo", "text/plain", utf8("hí")), send("POST", "/echo", "text/plain", ""),
    send("POST", "/echo", "text/plain;x=1", "a"), send("POST", "/echo", "text/html", "<p>"), send("POST", "/echo", "application/x-www-form-urlencoded", "a=1"),
    send("POST", "/echo", json, `"${"x".repeat(62)}"`), send("POST", "/echo", json, `"${"x".repeat(63)}"`), send("POST", "/echo", "text/plain", utf8("ñ".repeat(32))), chunked("/echo", "text/plain", "one", "two"), chunked("/echo", json, '{"a"', ":1}"), chunked("/echo", "text/plain", "x".repeat(40), "y".repeat(40)),
    send("POST", "/small", json, "12345"), send("POST", "/small", json, "123456"), chunked("/small", json, "123", "4567"), send("POST", "/echo", "application/x-tiny", "abc"), send("POST", "/echo", "application/x-tiny", "abcd"), send("POST", "/small", "application/x-tiny", "abcd"),
    send("PUT", "/echo", json, "[2]"), send("PATCH", "/echo", json, "[3]"), send("DELETE", "/echo", json, "[4]"), send("DELETE", "/echo", null, null), send("DELETE", "/echo", json, null), send("DELETE", "/echo", null, "[5]"), send("OPTIONS", "/echo", json, "[6]"), send("OPTIONS", "/echo", null, null), send("GET", "/echo-get", json, "[7]"),
    send("POST", "/echo", "application/x-sum", "12345"), send("POST", "/echo", "image/png", "123"), send("POST", "/echo", "application/x-fails", "123"), send("POST", "/upload", "application/octet-stream", "z".repeat(500)), chunked("/upload", "application/octet-stream", "abc", "de"), send("POST", "/not-read", "application/octet-stream", "z".repeat(50)),
    send("POST", "/nowhere", json, "[8]"), send("POST", "/nowhere", json, "{"), send("POST", "/nowhere", "text/odd", "x"), send("POST", "/p/1", json, "[8]"),
    "GET / HTTP/1.1\r\n\r\n", "nonsense\r\n\r\n", "GET /\xff HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n", `GET / HTTP/1.1\r\nHost: a\r\nX-Big: ${"b".repeat(17000)}\r\n\r\n`, "POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: x\r\n\r\n",
    "GET / HTTP/2.0\r\nHost: a\r\nConnection: close\r\n\r\n", "OPTIONS * HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n", "GET http://other.example/p/9?q=1 HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"
  ],
  scopes: [
    ...["/plain", "/plain?swap=1", "/plain?drop=1", "/plain?breaks=1", "/own", "/own?fail=1", "/none", "/a", "/a/", "/a/x", "/a/x?early=1", "/a/x?fail=1", "/a/boom", "/a/none", "/a/none/deep?x=1", "/a/missing", "/a/b", "/a/b/y", "/a/b/up", "/a/b/send", "/a/b/here", "/a/b/none", "/ab", "/c", "/c/", "/c/late", "/a/%zz", "/%zz"].map((p) => get(p)),
    ...["/plain", "/a/x", "/a/none", "/none"].map((p) => get(p).replace("GET", "HEAD")),
    send("POST", "/plain", json, '{"a":"b"}'), send("POST", "/plain", json, '{"a":"b"}', "X-Upper: 1\r\n"), send("POST", "/plain", json, "{"), send("POST", "/a/body", "application/x-a", "in a"), send("POST", "/typed", "application/x-a", "outside"), send("POST", "/a/body", "application/x-b", "none"), send("POST", "/a/none", "application/x-b", "none")
  ]
};

const exchange = (port, text) => new Promise((resolve) => {
  const socket = net.connect(port, "127.0.0.1");
  const chunks = [];
  socket.on("data", (c) => chunks.push(c));
  socket.on("error", () => {});
  socket.on("close", () => resolve(Buffer.concat(chunks).toString("latin1").replace(/\r\nDate: [^\r]*/g, "\r\nDate: now")));
  socket.write(Buffer.from(text, "latin1"));
});
/** A raw request as `inject` takes it, when it can say it. */
const asInject = (text) => {
  const [head, ...rest] = text.split("\r\n\r\n");
  const body = rest.join("\r\n\r\n");
  const [line, ...lines] = head.split("\r\n");
  const match = /^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS|TRACE) (\S+) HTTP\/1\.1$/.exec(line);
  if (!match || !/^\//.test(match[2]) || /[^\x20-\x7e]/.test(text.replace(/\r\n/g, "")) || /chunked|X-Big|GET[^]*GET/.test(text) || (/^(GET|HEAD) /.test(text) && body)) return null;
  const headers = Object.fromEntries(lines.map((l) => [l.slice(0, l.indexOf(":")), l.slice(l.indexOf(":") + 2)]));
  delete headers.Connection;
  delete headers["Content-Length"];
  return { method: match[1], url: match[2], headers, ...(body ? { payload: body } : {}) };
};
const clean = (line) => {
  const o = JSON.parse(line);
  for (const key of ["time", "pid", "hostname"]) delete o[key];
  if ("responseTime" in o) o.responseTime = 0;
  if (o.req) o.req.remotePort = 0;
  if (o.err) o.err.stack = o.err.stack.split("\n")[0];
  if (o.err) delete o.err.rawPacket;
  return JSON.stringify(o);
};

const golden = {};
for (const [name, build] of Object.entries(apps)) {
  for (const trustProxy of name === "requests" ? [false, "127.0.0.1"] : [false]) {
    let said = [];
    let lines = [];
    const logger = { level: "trace", stream: { write: (l) => { lines.push(clean(l)); } } };
    const app = build({ logger, trustProxy }, (text) => { said.push(text); });
    const address = await app.listen({ host: "127.0.0.1", port: 0 });
    const port = app.server.address().port;
    const entry = { wire: [], inject: [] };
    lines = [];
    for (const text of trustProxy ? [requests[name].find((r) => r.includes("X-Forwarded"))] : requests[name]) {
      const got = await exchange(port, text);
      await new Promise((resolve) => setTimeout(resolve, 5));
      entry.wire.push({ send: text, got, said, log: lines });
      said = [];
      lines = [];
    }
    for (const options of trustProxy ? [] : [...new Set(requests[name])].map(asInject).filter(Boolean)) {
      const res = await app.inject(options).then((r) => ({ status: r.statusCode, message: r.statusMessage, headers: Object.entries(r.headers).map(([k, v]) => [k, k === "date" ? "now" : v]), body: r.rawPayload.toString("latin1") }), (e) => ({ error: String(e) }));
      await new Promise((resolve) => setImmediate(resolve));
      entry.inject.push({ options, ...res, said });
      said = [];
    }
    await app.close();
    golden[trustProxy ? `${name} behind a proxy` : name] = entry;
    if (!address.endsWith(`:${port}`)) throw new Error(address);
  }
}
writeFileSync(`${here}/../golden/http.json`, `${JSON.stringify(golden, null, 1)}\n`);
