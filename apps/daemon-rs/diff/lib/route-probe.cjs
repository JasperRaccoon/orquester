// Preloaded into the TypeScript daemon by coverage.mjs: writes every route each Fastify app registers.
const { subscribe } = require("node:diagnostics_channel");
const { appendFileSync } = require("node:fs");
let app = 0;
subscribe("fastify.initialization", ({ fastify }) => {
  const id = app++;
  fastify.addHook("onRoute", (route) => {
    for (const method of [route.method].flat()) appendFileSync(process.env.DIFF_ROUTES_FILE, `${id}\t${method}\t${route.url}\t${route.websocket ? "ws" : ""}\n`);
  });
});
