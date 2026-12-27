// The named programs of fetch, for web.mjs.
import zlib from "node:zlib";

const ok = (body = "hi", more = "") => `HTTP/1.1 200 OK\r\n${more}Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${Buffer.from(body).toString("latin1")}`;
const f = (more = {}) => ({ op: "fetch", path: "/", ...more });
const to = (status, location, more = "") => `HTTP/1.1 ${status} Moved\r\nLocation: ${location}\r\n${more}Content-Length: 5\r\n\r\nmoved`;
const coded = (coding, data, more = "") => [`HTTP/1.1 200 OK\r\nContent-Encoding: ${coding}\r\n${more}Content-Length: ${data.length}\r\n\r\n`, ["base64", Buffer.from(data).toString("base64")]];
const one = { connections: 1 };
const long = "the same words again and again, ".repeat(40);

export const fetchPrograms = {
  "fetch: what is sent": {
    agent: one, server: [Array(20).fill([ok()])],
    ops: [f({ path: "/a?b=c#d" }), f({ path: "/?" }), f({ path: "/caf\u00e9 x" }), f({ method: "POST" }), f({ method: "put", body: "caf\u00e9" }), f({ method: "PATCH", body: { params: { a: "1 2", "\u00e9": "&" } } }), f({ method: "POST", body: { bytes: "\xff\x00" } }),
      f({ method: "delete" }), f({ method: "DELETE", body: "x" }), f({ method: "PROPFIND" }), f({ method: "POST", body: ["one", "two"] }), f({ method: "POST", body: [] }), f({ method: "POST", body: "" }),
      f({ method: "POST", body: "{}", headers: { "Content-Type": "application/json", Authorization: "Bearer x", accept: "text/event-stream", Host: "other.test", "User-Agent": "me", Connection: "close" } })],
  },
  "fetch: headers that change others": {
    agent: one, server: [Array(20).fill([ok()])],
    ops: [f({ headers: { "If-None-Match": '"x"' } }), f({ headers: { "if-modified-since": "x", "Cache-Control": "a" } }), f({ headers: { Range: "bytes=0-1" } }), f({ headers: { Range: "bytes=0-1", "Accept-Encoding": "br" } }), f({ headers: { "accept-encoding": "identity" } }), f({ headers: { "sec-fetch-mode": "x", "Accept-Language": "es" } }),
      f({ headers: [["X-A", " 1 "], ["x-a", "2"], ["Cookie", "a"], ["cookie", "b"], ["Set-Cookie", "c"], ["set-cookie", "d"]] })],
  },
  "fetch: refused before anything is sent": {
    server: [[[ok()]]],
    ops: [f({ path: "nonsense" }), f({ path: "" }), f({ path: "http://u:p@h.test/" }), f({ path: "http://" }), f({ method: "A B" }), f({ method: "connect" }), f({ method: "TRACE" }), f({ method: "" }), f({ body: "x" }), f({ method: "HEAD", body: "" }), f({ headers: { "a b": "1" } }), f({ headers: { a: "1\n2" } }), f({ headers: { "": "1" } }),
      f({ headers: { a: "\u20ac" } }), f({ headers: { "x\u20ac": "1" } }), f({ method: "\u20ac" })],
  },
  "fetch: nowhere to go": { server: [[]], ops: [f({ path: "http://127.0.0.1:22/" }), f({ path: "https://127.0.0.1:6000/" }), f({ path: "about:blank" }), f({ path: "file:///etc/passwd" }), f({ path: "ftp://h.test/" }), f({ path: "chrome://x" }), f({ path: "blob:nodedata:x" }), f({ closed: true })] },
  "fetch: undici does not take it": { server: [[[ok()]]], ops: [f({ headers: { "Transfer-Encoding": "chunked" } }), f({ headers: { expect: "100-continue" } }), f({ headers: { a: "1\u00012" } }), f({ method: "POST", body: "abc", headers: { "content-length": "5" } }), f({ headers: { upgrade: "x" } })] },
  "fetch: data": {
    server: [[]],
    ops: ["data:,", "data:,a%20b%zz", "data:text/html,<b>caf\u00e9</b>", "data:text/plain;base64,aGk=", "data:text/plain ;  charset=x ; base64,aGk", "data:;base64,a", "data:;charset=utf-8,x", "data:nonsense,x", "data:a/b;c=\"d e\\\"\";C=2;f=;g=\"\",x#frag", "data:x", "data:text/plain;base64,*"].map((path) => f({ path, read: path.includes("zz") ? "bytes" : "text" })),
  },
  "fetch: informational and empty": { server: [[["HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n", ok()], ["HTTP/1.1 204 No Content\r\n\r\n"], ["HTTP/1.1 304 Not Modified\r\nContent-Length: 7\r\nETag: x\r\n\r\n"]], [["HTTP/1.1 205 Reset\r\nContent-Length: 0\r\n\r\n"], ["HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]]], agent: one, ops: [f(), f(), f(), { op: "wait", ms: 10 }, f(), f(), f({ method: "HEAD" })] },
  "fetch: status text and headers": { server: [[["HTTP/1.1 200 \xc3\xa9\xe9 \r\nx-h: caf\xe9 \xc3\xa9\r\nSet-Cookie: a=1\r\nset-cookie: b=2\r\nX-D: 1\r\nx-d: 2\r\nX-E:\r\nX-E: 3\r\nX-S:  padded \t \r\nA: z\r\nContent-Length: 2\r\n\r\nhi"]]], ops: [f()] },
  "fetch: reading": { agent: one, server: [Array(12).fill([ok('\ufeff{"a":"\u00e9"}')])], ops: ["text", "json", "bytes", "iterate", "cancel", "first", "twice"].map((read) => f({ read })) },
  "fetch: not json": { agent: one, server: [[[ok("")], [ok("<html>")], [ok("{\"a\":")]]], ops: [f({ read: "json" }), f({ read: "json" }), f({ read: "json" })] },
  "fetch: codings": {
    agent: one,
    server: [[coded("gzip", zlib.gzipSync(long)), coded("x-gzip", zlib.gzipSync(long)), coded("deflate", zlib.deflateSync(long)), coded("deflate", zlib.deflateRawSync(long)), coded("br", zlib.brotliCompressSync(long)), coded("zstd", zlib.zstdCompressSync(long)), coded("gzip, BR", zlib.brotliCompressSync(zlib.gzipSync(long))),
      coded("identity", "plain"), coded("gzip, nope", "plain"), coded("nope, gzip", "plain"), coded("gzip,gzip,gzip,gzip,gzip,gzip", "x")]],
    ops: Array(11).fill(f()),
  },
  "fetch: codings gone wrong": {
    server: [[coded("gzip", "not gzip at all")], [coded("deflate", "\x78nonsense")], [coded("br", "\xff\xff\xff\xffnonsense")], [coded("zstd", "nonsense and more of it")], [coded("gzip", zlib.gzipSync(long).subarray(0, 30))], [coded("br", zlib.brotliCompressSync(long).subarray(0, 20))], [coded("gzip", "")], [coded("deflate", "")], [coded("br", "")], [coded("gzip", Buffer.concat([zlib.gzipSync("a"), zlib.gzipSync("b")]))], [coded("gzip", Buffer.concat([zlib.gzipSync("a"), Buffer.from("rubbish")]))]],
    ops: Array.from({ length: 11 }, () => [f(), { op: "wait", ms: 5 }]).flat(),
  },
  "fetch: HEAD of something coded": { agent: one, server: [[["HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 50\r\n\r\n"]]], ops: [f({ method: "HEAD" })] },
  "fetch: redirected": {
    agent: one,
    server: [[[to(301, "/one?x=1")], [to(302, "two#there")], [ok("end")], [to(301, "/a")], [ok("a")], [to(302, "/b")], [ok("b")], [to(303, "/c")], [ok("c")], [to(307, "/d")], [ok("d")], [to(308, "/e")], [ok("e")], [to(303, "/f")], [ok("f")]]],
    ops: [f({ path: "/zero#here" }), f({ method: "POST", body: "x", headers: { "Content-Language": "es", "X-Kept": "1" } }), f({ method: "PUT", body: "x" }), f({ method: "PUT", body: "x" }), f({ method: "POST", body: "x" }), f({ method: "PUT", body: "x" }), f({ method: "GET" })],
  },
  "fetch: redirected elsewhere": {
    agent: one,
    server: [[[to(302, "http://localhost:PORT/next")], [ok("there")], [ok("back")]], [[ok("other")]], [[to(302, "/")]]],
    ops: [f({ headers: { Authorization: "secret", Cookie: "c", "X-Kept": "1" } })],
  },
  "fetch: redirects not taken": {
    agent: one,
    server: [[[to(301, "/x")], [to(302, "/x")], ["HTTP/1.1 302 Found\r\nContent-Length: 2\r\n\r\nno"], [to(300, "/x")], [to(302, "http://[")], [to(302, "ftp://h.test/")], [to(302, "http://u:p@h.test/")], [to(302, "http://127.0.0.1:22/")], [to(302, "data:,x")], ["HTTP/1.1 302 Found\r\nLocation:\r\nContent-Length: 2\r\n\r\nno"]]],
    ops: [f({ redirect: "manual" }), f({ redirect: "error" }), f(), f(), f(), f(), f(), f(), f()],
  },
  "fetch: a stream is not sent twice": { agent: one, server: [[[to(307, "/x")], [to(303, "/y")], [ok("y")]]], ops: [f({ method: "POST", body: ["a"] }), f({ method: "POST", body: ["a"] })] },
  "fetch: redirected for ever": { agent: one, server: [Array(30).fill([to(302, "/again")])], ops: [f()] },
  "fetch: answers of proxies": { agent: one, server: [[["HTTP/1.1 407 Proxy\r\nContent-Length: 0\r\n\r\n"], ["HTTP/1.1 401 No\r\nWWW-Authenticate: Basic\r\nContent-Length: 2\r\n\r\nno"], ["HTTP/1.1 421 Misdirected\r\nContent-Length: 2\r\n\r\nno"], [ok("second")], ["HTTP/1.1 421 Misdirected\r\nContent-Length: 2\r\n\r\nno"], ["HTTP/1.1 421 Misdirected\r\nContent-Length: 2\r\n\r\nyo"]]], ops: [f(), f(), f({ method: "POST", body: "x" }), f()] },
  "fetch: no answer": { agent: { headersTimeout: 60 }, server: [[[]], [[["end"]]], [[["reset"]]], [["SSH-2.0-x\r\n"]], [["HTTP/1.1 200 OK\r\nConte", ["end"]]]], ops: [f(), f(), f(), f(), f()] },
  "fetch: broken bodies": {
    agent: { bodyTimeout: 60 },
    server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"]], [["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab", ["wait", 20], ["end"]]], [["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\nzz\r\n"]], [["HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nab", ["wait", 20], ["end"]]], [["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab", ["wait", 20], ["reset"]]]],
    ops: [f(), f({ read: "iterate" }), f(), f(), f()],
  },
  "fetch: body to the end": { server: [[["HTTP/1.1 200 OK\r\n\r\nab", ["wait", 20], "cd", ["end"]]]], ops: [f()] },
  "fetch: aborted before": { server: [[[ok()]]], ops: [f({ signal: "now" }), f({ signal: "reason", method: "POST", body: "x" })] },
  "fetch: aborted waiting": { server: [[[["wait", 200], ok()]]], ops: [f({ signal: 20 }), f({ signal: { timeout: 20 } }), f({ signal: 20, method: "POST", body: ["a", ["wait", 100], "b"] })] },
  "fetch: aborted reading": { server: [[["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"]]], ops: [f({ signal: 40 }), f({ signal: { timeout: 40 }, read: "iterate" }), f({ signal: 20, after: 50 }), f({ signal: 40, read: "cancel" })] },
  "fetch: aborted once it is over": { server: [[[ok()]]], ops: [f({ signal: 30 }), { op: "wait", ms: 60 }, f({ signal: 20, after: 40 })] },
  "fetch: body fails": { server: [[[ok()]]], ops: [f({ method: "POST", body: ["a", ["fail", "boom"]] }), f({ method: "POST", body: [["fail", "at once"]] })] },
  "fetch: large": { agent: one, server: [[["HTTP/1.1 200 OK\r\nContent-Length: 300000\r\n\r\n", ["repeat", "z", 300_000]], [ok()], ["HTTP/1.1 200 OK\r\nContent-Length: 300000\r\n\r\n", ["repeat", "z", 300_000]]]], ops: [f({ after: 30 }), f({ method: "POST", body: [["repeat", "q", 100_000], ["repeat", "r", 100_000]] }), f({ read: "first" })] },
  "fetch: chunks as they come": { server: [[["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", "2\r\nab\r\n", ["wait", 10], "2\r\ncd\r\n0\r\n\r\n"]]], ops: [f({ read: "iterate" })] },
  "fetch: agent closed": { server: [[[ok()]]], ops: [f(), { op: "close" }, f()] },
  "fetch: mocks": {
    server: [[]], netConnect: false, mocks: [{ origin: "https://acme.com", on: { path: "/", method: "POST", body: "{\"a\":1}" }, status: 200, body: "mocked", headers: { "x-m": "1" } }],
    ops: [f({ path: "https://acme.com/", method: "POST", body: '{"a":1}' }), f({ path: "https://acme.com/" })],
  },
};
