// The apps `src/golden_test.rs` declares again in Rust. `say(text)` records what ran, in its order.
import { createRequire } from "node:module";
import { dirname } from "node:path";
import { Readable, Transform } from "node:stream";
import { fileURLToPath } from "node:url";
export const here = dirname(fileURLToPath(import.meta.url));
export const daemon = createRequire(`${here}/../../../../../daemon/package.json`);
export const Fastify = daemon("fastify");
export const websocketPlugin = daemon("@fastify/websocket");
export const fastifyStatic = daemon("@fastify/static");
const error = (message, props) => Object.assign(new Error(message), props);

export const apps = {
  replies(options) {
    const app = Fastify(options);
    app.get("/object", async () => ({ a: 1, b: [true, null], c: "ñ" }));
    app.get("/string", async () => "héllo");
    app.get("/html", (_r, reply) => { reply.type("text/html").send("<p>hi</p>"); });
    app.get("/buffer", async () => Buffer.from([0, 1, 255]));
    app.get("/null", async () => null);
    app.get("/undefined", (_r, reply) => { reply.send(); });
    app.get("/undefined-async", async (_r, reply) => { reply.code(200); });
    app.get("/number", async () => 12);
    app.get("/zero", async () => 0);
    app.get("/bool", async () => false);
    app.get("/list", async () => [1, "2"]);
    app.get("/empty", async () => "");
    app.get("/stream", async () => Readable.from([Buffer.from("one "), Buffer.from("two")]));
    app.get("/stream-typed", (_r, reply) => reply.type("text/csv").header("content-length", 7).send(Readable.from([Buffer.from("one "), Buffer.from("two")])));
    app.get("/204", async (_r, reply) => reply.code(204).send());
    app.get("/204-body", async (_r, reply) => reply.code(204).send({ gone: 1 }));
    app.get("/304", async (_r, reply) => reply.code(304).send());
    app.get("/304-body", async (_r, reply) => reply.code(304).send("same"));
    app.get("/headers", async (_r, reply) => reply.code(201).headers({ "X-One": "1", "x-two": 2 }).header("X-Three", "3").send({ ok: true }));
    app.get("/cookies", async (_r, reply) => reply.header("set-cookie", "a=1").header("Set-Cookie", "b=2").header("set-cookie", ["c=3", "d=4"]).send("ok"));
    app.get("/header-again", async (_r, reply) => reply.header("x-a", "1").header("X-A", "2").removeHeader("X-None").send("ok"));
    app.get("/error", async () => { throw new Error("broken"); });
    app.get("/error-422", async () => { throw error("unprocessable", { statusCode: 422, code: "E_NO" }); });
    app.get("/error-status", async () => { throw error("teapot", { status: 418 }); });
    app.get("/error-399", async () => { throw error("low", { statusCode: 399 }); });
    app.get("/error-headers", async () => { throw error("slow down", { statusCode: 429, headers: { "Retry-After": "7", "x-list": ["a", "b"] } }); });
    app.get("/error-kept", async (_r, reply) => { reply.code(409).type("text/html"); throw new Error("conflict"); });
    app.get("/send-error", (_r, reply) => { reply.code(503).send(new Error("later")); });
    app.get("/type-error", async () => { throw new TypeError("not a thing"); });
    app.get("/redirect", async (_r, reply) => reply.redirect("/else where"));
    app.get("/redirect-301", async (_r, reply) => reply.redirect("/moved", 301));
    app.get("/redirect-code", async (_r, reply) => reply.code(307).redirect("/kept"));
    app.get("/json-text", async (_r, reply) => reply.type("application/json").send('{"raw":1}'));
    app.get("/json-object", async (_r, reply) => reply.type("application/problem+json").send({ a: 1 }));
    app.get("/json-semicolon", async (_r, reply) => reply.type("application/json;").send({ a: 1 }));
    app.get("/json-latin", async (_r, reply) => reply.type("application/json; charset=latin1").send({ a: 1 }));
    app.get("/wrong-type", async (_r, reply) => reply.type("text/plain").send({ a: 1 }));
    app.get("/wrong-number", async (_r, reply) => reply.type("text/plain").send(5));
    app.get("/typed-null", async (_r, reply) => reply.type("text/plain").send(null));
    app.get("/typed-buffer", async (_r, reply) => reply.type("image/png").send(Buffer.from("png")));
    app.get("/twice", (_r, reply) => { reply.send("first"); reply.send("second"); });
    app.get("/send-and-return", async (_r, reply) => { reply.send("sent"); return { also: 1 }; });
    app.get("/hijack", async (_r, reply) => { reply.hijack(); reply.raw.writeHead(200, { "x-raw": "1" }); reply.raw.end("by hand"); });
    app.get("/raw-end", async (_r, reply) => { reply.raw.setHeader("x-raw", "2"); reply.raw.end("raw"); return reply; });
    app.get("/bad-code", async (_r, reply) => reply.code(999).send("never"));
    app.get("/bad-header", async (_r, reply) => reply.header("x-bad", "a\nb").send("never"));
    app.get("/length", async (_r, reply) => reply.header("content-length", "3").send("wrong"));
    app.get("/serializer", async (_r, reply) => reply.type("text/yaml").serializer((o) => `a: ${o.a}`).send({ a: 5 }));
    app.get("/stream-fails", async () => new Readable({ read() { this.destroy(error("no disk", { statusCode: 507 })); } }));
    app.get("/call-not-found", (_r, reply) => { reply.callNotFound(); });
    app.get("/later", (_r, reply) => { setImmediate(() => reply.send({ later: true })); });
    app.get("/get-headers", async (_r, reply) => {
      reply.header("X-One", "1");
      return { has: reply.hasHeader("x-one"), one: reply.getHeader("X-ONE"), none: reply.getHeader("no") ?? null, all: reply.getHeaders(), code: reply.statusCode, sent: reply.sent };
    });
    return app;
  },

  requests(options) {
    const app = Fastify({ ...options, maxParamLength: 20, bodyLimit: 64, trustProxy: options?.trustProxy });
    const show = async (request) => ({
      method: request.method, url: request.url, params: request.params, query: request.query, id: request.id,
      hostname: request.hostname, ip: request.ip, ips: request.ips ?? null, protocol: request.protocol,
      route: request.routeOptions.url, methods: request.routeOptions.method, limit: request.routeOptions.bodyLimit, is404: request.is404
    });
    app.get("/", show);
    app.get("/p/:id", show);
    app.get("/p/static", show);
    app.get("/p/:id/sub/:other", show);
    app.get("/p/:id/sub/fixed", show);
    app.get("/w/*", show);
    app.get("/w/known", show);
    app.get("/w/known/*", show);
    app.get("/Case/Path", show);
    app.get("/slash/", show);
    app.get("/f/:name.:ext", show);
    app.get("/at/:hour(^\\d{2})h:minute(^\\d{2})m", show);
    app.get("/ñandú/:x", show);
    app.get("/opt/:maybe?", show);
    app.get("/a%2Fb", show);
    app.route({ method: ["PUT", "DELETE", "OPTIONS"], url: "/many/:id", handler: show });
    const echo = async (request) => ({ type: typeof request.body, body: request.body ?? null });
    app.post("/echo", echo);
    app.put("/echo", echo);
    app.patch("/echo", echo);
    app.delete("/echo", echo);
    app.options("/echo", echo);
    app.post("/small", { bodyLimit: 5 }, echo);
    app.get("/echo-get", echo);
    app.addContentTypeParser("application/x-sum", { parseAs: "buffer" }, (_r, body, done) => done(null, { bytes: body.length }));
    app.addContentTypeParser("application/x-tiny", { parseAs: "string", bodyLimit: 3 }, (_r, body, done) => done(null, `<${body}>`));
    app.addContentTypeParser(/^image\/.*/, { parseAs: "buffer" }, async (_r, body) => `image ${body.length}`);
    app.addContentTypeParser("application/octet-stream", (_r, payload, done) => done(null, payload));
    app.addContentTypeParser("application/x-fails", { parseAs: "string" }, (_r, _b, done) => done(error("cannot read this", { statusCode: 406 })));
    app.post("/upload", async (request) => {
      let n = 0;
      for await (const chunk of request.body) n += chunk.length;
      return { n };
    });
    app.post("/not-read", async () => "left there");
    return app;
  },

  scopes(options, say) {
    const app = Fastify(options);
    const note = (name) => async (request) => { say(`${name} ${request.method} ${request.url}`); };
    app.addHook("onRequest", note("root onRequest"));
    app.addHook("preParsing", async (request, _reply, payload) => {
      say("root preParsing");
      if (!request.headers["x-upper"]) return payload;
      const upper = new Transform({ transform(c, _e, done) { done(null, c.toString().toUpperCase()); } });
      return payload.pipe(upper);
    });
    app.addHook("preValidation", async (request) => { say(`root preValidation ${typeof request.body}`); });
    app.addHook("preHandler", note("root preHandler"));
    app.addHook("preSerialization", async (_r, _reply, payload) => { say("root preSerialization"); return Array.isArray(payload) ? { wrapped: payload } : payload; });
    app.addHook("onSend", async (_r, reply, payload) => {
      say(`root onSend ${payload === undefined ? "undefined" : payload === null ? "null" : typeof payload}`);
      reply.header("x-root", "1");
    });
    app.addHook("onResponse", async (_r, reply) => { say(`root onResponse ${reply.statusCode}`); });
    app.addHook("onError", async (_r, _reply, error) => { say(`root onError ${error.message}`); });
    app.get("/plain", async () => "plain");
    app.post("/plain", async (request) => request.body);
    app.get("/own", {
      onRequest: [note("own onRequest 1"), note("own onRequest 2")],
      preHandler: async (_r, reply) => { say("own preHandler"); reply.header("x-own", "1"); },
      onSend: async (_r, _reply, payload) => `[${payload}]`,
      onResponse: async () => { say("own onResponse"); },
      errorHandler: (error, _r, reply) => { reply.code(400).send({ own: error.message }); }
    }, async (request) => { if (request.query.fail) throw new Error("own failure"); return "own"; });
    app.register(async (scope) => {
      scope.addHook("onRequest", note("a onRequest"));
      scope.addHook("preHandler", async (request, reply) => { if (request.query.early) return reply.code(202).send({ early: true }); if (request.query.fail) throw Object.assign(new Error("in the hook"), { statusCode: 403 }); });
      scope.setErrorHandler((error, _request, reply) => { say(`a errorHandler ${error.message}`); reply.code(error.statusCode ?? 500).send({ a: error.message }); });
      scope.setNotFoundHandler({ preHandler: async () => { say("a 404 preHandler"); } }, async (request, reply) => { say("a 404"); return reply.code(404).send({ a: "none", url: request.url, is404: request.is404 }); });
      scope.addContentTypeParser("application/x-a", { parseAs: "string" }, async (_r, body) => ({ a: body }));
      scope.get("/", async () => "a root");
      scope.get("/x", async () => ["x"]);
      scope.get("/boom", async () => { throw new Error("boom"); });
      scope.get("/missing", (_r, reply) => { reply.callNotFound(); });
      scope.post("/body", async (request) => request.body);
      scope.register(async (inner) => {
        inner.addHook("onRequest", note("b onRequest"));
        inner.setErrorHandler(async (error, _request, reply) => {
          say(`b errorHandler ${error.message}`);
          if (error.message === "up") throw new Error("to the parent");
          if (error.message === "send") { reply.send(new Error("sent up")); return reply; }
          return { b: error.message };
        });
        inner.get("/y", async () => ({ y: 1 }));
        inner.get("/up", async () => { throw new Error("up"); });
        inner.get("/send", async () => { throw new Error("send"); });
        inner.get("/here", async (_r, reply) => { reply.code(410); throw new Error("here"); });
      }, { prefix: "/b" });
    }, { prefix: "/a" });
    app.register(async (scope) => {
      scope.get("/", { prefixTrailingSlash: "slash" }, async () => "c with a slash");
      scope.get("/late", async () => "late");
      scope.addHook("onRequest", async (_r, reply) => { say("c onRequest"); return reply.code(401).send("no"); });
    }, { prefix: "c" });
    app.post("/typed", async (request) => request.body);
    app.addHook("onSend", async (request, _reply, payload) => { if (request.query.swap) return "swapped"; if (request.query.drop) return null; if (request.query.breaks) throw new Error("onSend broke"); return payload; });
    return app;
  }
};
