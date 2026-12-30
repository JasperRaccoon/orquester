export default {
  name: "malformed",
  about: "bad JSON, content types, sizes, encodings, methods and raw HTTP no client would send",
  async run(d) {
    await d.start();
    const send = (step, body, headers = {}, path = "/api/workspaces", method = "POST") => d.call(method, path, { body, headers, step });
    await send("broken JSON", "{\"name\":", { "content-type": "application/json" });
    await send("JSON with a trailing comma", "{\"name\":\"a\",}", { "content-type": "application/json" });
    await send("an empty JSON body", "", { "content-type": "application/json", "content-length": "0" });
    await send("JSON null", "null", { "content-type": "application/json" });
    await send("a JSON string", "\"name\"", { "content-type": "application/json" });
    await send("a JSON array", "[1]", { "content-type": "application/json" });
    await send("a poisoned prototype", "{\"__proto__\":{\"x\":1},\"name\":\"a\"}", { "content-type": "application/json" });
    await send("a poisoned constructor", "{\"constructor\":{\"prototype\":{\"x\":1}},\"name\":\"a\"}", { "content-type": "application/json" });
    await send("JSON with a BOM", "\ufeff{\"name\":\"bom\"}", { "content-type": "application/json" });
    await send("a charset", "{\"name\":\"charset\"}", { "content-type": "application/json; charset=utf-8" });
    await send("invalid UTF-8 in JSON", Buffer.from([0x7b, 0x22, 0x6e, 0x22, 0x3a, 0x22, 0xff, 0xfe, 0x22, 0x7d]), { "content-type": "application/json" });
    await send("no content type", "{\"name\":\"a\"}");
    await send("text/plain", "name", { "content-type": "text/plain" });
    await send("a form", "name=a", { "content-type": "application/x-www-form-urlencoded" });
    await send("XML", "<name/>", { "content-type": "application/xml" });
    await send("a content type that is no type", "x", { "content-type": "garbage" });
    await send("a body over 1 MiB", JSON.stringify({ name: "x".repeat(1024 * 1024) }), { "content-type": "application/json" });
    await send("a body just under 1 MiB", JSON.stringify({ name: "x".repeat(1024 * 1024 - 12) }), { "content-type": "application/json" });
    await send("a DELETE with a broken body", "{", { "content-type": "application/json" }, "/api/workspaces/nope", "DELETE");
    await send("a GET with a body", "{}", { "content-type": "application/json" }, "/api/workspaces", "GET");

    for (const path of ["/api/unknown", "/api/workspaces/", "/api//workspaces", "/API/workspaces", "/api/workspaces?x=1&x=2", "/api/workspaces/%zz/projects", "/api/workspaces/%E0%A4%A/projects", "/api/workspaces/a%2Fb/projects", "/api/workspaces/..%2f/projects", "/api/workspaces/%00/projects", "/api/workspaces/%F0%9F%99%82/projects", `/api/workspaces/${"w".repeat(300)}/projects`, `/api/sessions/${"s".repeat(2100)}/thread`, "/api/info#fragment", "/api/info?", "/api/info;a=b", "/health/", "/"]) await d.get(path, { step: `GET ${path.length > 80 ? `${path.slice(0, 40)}… (${path.length})` : path}` });
    await d.call("HEAD", "/api/workspaces");
    for (const method of ["OPTIONS", "PATCH", "PUT", "DELETE", "TRACE", "PROPFIND"]) await d.call(method, "/api/info", { step: `${method} /api/info` });
    await d.call("HEAD", "/health");
    await d.call("HEAD", "/api/workspaces");
    await d.get("/api/unknown", { via: "unix" });
    await d.get("/api/info", { via: "unix", headers: { authorization: "Bearer nonsense" }, step: "the unix socket ignores a bearer" });

    const auth = `Authorization: Bearer ${d.token}\r\n`;
    d.pairs.push([d.token, "<token>"]);
    await d.raw("no Host header", `GET /health HTTP/1.1\r\nConnection: close\r\n\r\n`);
    await d.raw("HTTP/1.0", `GET /health HTTP/1.0\r\n\r\n`);
    await d.raw("not HTTP", `hello there\r\n\r\n`);
    await d.raw("an unknown method", `FOO /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n`);
    await d.raw("a space in the path", `GET /health and more HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n`);
    await d.raw("both lengths", `POST /api/workspaces HTTP/1.1\r\nHost: x\r\n${auth}Content-Type: application/json\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n`);
    await d.raw("a chunked body", `POST /api/workspaces HTTP/1.1\r\nHost: x\r\n${auth}Content-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n11\r\n{"name":"chunky"}\r\n0\r\n\r\n`);
    await d.raw("a bad chunk size", `POST /api/workspaces HTTP/1.1\r\nHost: x\r\n${auth}Content-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\nzz\r\n{}\r\n0\r\n\r\n`);
    await d.raw("a header over 16 KiB", `GET /health HTTP/1.1\r\nHost: x\r\nX-Big: ${"a".repeat(17_000)}\r\nConnection: close\r\n\r\n`);
    await d.raw("two pipelined requests", `GET /health HTTP/1.1\r\nHost: x\r\n\r\nGET /api/auth/info HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n`);
    await d.raw("Expect: 100-continue", `POST /api/workspaces HTTP/1.1\r\nHost: x\r\n${auth}Content-Type: application/json\r\nExpect: 100-continue\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{"name":"cont"}`);
    await d.raw("an upgrade to nothing", `GET /health HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n`);
    await d.raw("a socket without a key", `GET /ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\r\n`);
    await d.raw("a socket of an old version", `GET /ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 7\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n`);
    await d.raw("on the unix socket: not HTTP", `hello\r\n\r\n`, { via: "unix" });
    await d.get("/api/workspaces");
    await d.stop();
    d.recordAppdir();
    d.recordLogs();
  }
};
