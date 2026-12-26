// Preloaded into the TypeScript daemon by the side `altered`: small wrong answers the harness must catch.
const { subscribe } = require("node:diagnostics_channel");
const { randomUUID } = require("node:crypto");
subscribe("fastify.initialization", ({ fastify }) => {
  fastify.addHook("onSend", async (request, reply, payload) => {
    const at = `${request.method} ${request.url.split("?")[0]}`;
    if (at === "GET /api/info") return payload.replace('"protocol":1', '"protocol":2'); // a value
    if (at === "GET /health") return payload.replace('"ok":true,"service":"orquester"', '"service":"orquester","ok":true'); // the order of keys
    if (at === "GET /api/config/client") reply.header("cache-control", "no-store"); // a header
    if (at === "GET /api/todos") return payload.replace(/"id":"[0-9a-f-]{36}"/, `"id":"${randomUUID()}"`); // an id that is another's
    if (at === "GET /api/config/daemon") reply.code(203); // a status
    return payload;
  });
});
