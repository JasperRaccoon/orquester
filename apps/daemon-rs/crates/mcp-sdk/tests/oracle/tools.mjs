// The server both sides of the differential tests talk to; its twin is `src/testing.rs`.
import { sdk, zod } from "./lib.mjs";
const { McpServer } = await sdk("server/mcp.js");
const { McpError, UrlElicitationRequiredError, ListRootsResultSchema, ListResourcesRequestSchema } = await sdk("types.js");
const { z } = await zod();

const text = (value) => ({ content: [{ type: "text", text: typeof value === "string" ? value : JSON.stringify(value) }] });

/** `note` hears what a client cannot see. */
export function makeServer(note = () => {}) {
  const server = new McpServer(
    { name: "oracle", title: "The Oracle", version: "1.2.3", websiteUrl: "https://example.com/" },
    { instructions: "Ask, ünd you shall\nreceive.", capabilities: { logging: {}, resources: { subscribe: true } } }
  );
  const tools = {};
  const add = (name, config, cb) => { tools[name] = server.registerTool(name, config, cb); };
  add("echo", {
    title: "Echo",
    description: "Gives back what it got.\n\n\"Quoted\" — ünïcode \u2028 😀",
    inputSchema: {
      text: z.string().min(1).describe("What to say"),
      count: z.number().int().min(1).max(5).optional(),
      kind: z.enum(["a", "b"]).default("a").describe("Which"),
      list: z.array(z.object({ id: z.string(), at: z.union([z.string(), z.number()]).nullable() }).strict()).max(3).optional(),
      map: z.record(z.boolean()).optional(),
      "2": z.literal("two").optional()
    },
    annotations: { title: "Echoes", readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    _meta: { "orquester/tier": "read", n: 1, nested: { b: [1, 2.5, null], a: "x" } }
  }, async (args) => text(args));
  add("noargs", { description: "Takes nothing" }, async (extra) => text({ id: extra.requestId, meta: extra._meta ?? null, aborted: extra.signal.aborted }));
  add("empty", { inputSchema: {} }, async (args) => text(args));
  add("strict", { inputSchema: z.object({ path: z.string().min(1) }).strict(), annotations: {} }, async (args) => text(args));
  add("union", {
    description: "No object",
    inputSchema: z.discriminatedUnion("op", [z.object({ op: z.literal("x"), n: z.number() }), z.object({ op: z.literal("y") })])
  }, async (args) => text(args));
  add("output", { inputSchema: { mode: z.string() }, outputSchema: { n: z.number(), s: z.string().optional() } }, async ({ mode }) => {
    if (mode === "good") return { ...text("ok"), structuredContent: { n: 1, s: "é", extra: true } };
    if (mode === "bad") return { ...text("ok"), structuredContent: { n: "1" } };
    if (mode === "error") return { ...text("no"), isError: true };
    return text("none");
  });
  add("content", {}, async () => ({
    content: [
      { type: "image", data: "aGk=", mimeType: "image/png" },
      { type: "resource_link", name: "r", uri: "file:///x", description: "d" },
      { type: "resource", resource: { uri: "file:///y", text: "t" }, annotations: { priority: 0.5 } },
      { type: "audio", data: "", mimeType: "audio/wav" }
    ],
    _meta: { took: 5 },
    more: [1]
  }));
  add("throws", { inputSchema: { how: z.string() } }, async ({ how }) => {
    if (how === "mcp") throw new McpError(-32001, "no such session", { id: 7 });
    if (how === "url") throw new UrlElicitationRequiredError([{ mode: "url", message: "Sign in", url: "https://example.com/a", elicitationId: "e1" }]);
    if (how === "zod") z.object({ a: z.string() }).parse({ a: 1 });
    if (how === "malformed") return { content: [{ type: "text" }] };
    if (how === "nothing") return {};
    throw new Error(`bösum "${how}"`);
  });
  add("wait", {}, (extra) => new Promise((resolve) => {
    note("waiting");
    extra.signal.addEventListener("abort", () => { note(`aborted: ${extra.signal.reason}`); resolve(text("aborted")); });
  }));
  add("progress", { inputSchema: { steps: z.number() } }, async ({ steps }, extra) => {
    for (let i = 1; i <= steps; i += 1) {
      await extra.sendNotification({ method: "notifications/progress", params: { progressToken: extra._meta?.progressToken ?? 0, progress: i, total: steps, message: `step ${i}` } });
    }
    return text("done");
  });
  add("ask", {}, async (extra) => {
    try { return text(await extra.sendRequest({ method: "roots/list" }, ListRootsResultSchema)); }
    catch (e) { return text(`${e.code}: ${e.message}`); }
  });
  add("log", { inputSchema: { level: z.string(), session: z.string().optional() } }, async ({ level, session }) => {
    await server.sendLoggingMessage({ level, logger: "l", data: { level } }, session);
    return text("logged");
  });
  add("change", { inputSchema: { what: z.string() } }, async ({ what }) => {
    if (what === "disable") tools.echo.disable();
    if (what === "enable") tools.echo.enable();
    if (what === "remove") tools.empty.remove();
    if (what === "rename") tools.noargs.update({ name: "renamed", title: "Renamed" });
    if (what === "schema") tools.strict.update({ paramsSchema: { path: z.string(), n: z.number().optional() }, description: "now", callback: async (args) => text({ now: args }) });
    if (what === "add") add("added", { title: "Added" }, async () => text("new"));
    if (what === "again") add("echo", {}, async () => text("never"));
    return text(what);
  });
  server.server.setRequestHandler(ListResourcesRequestSchema, async (request) => ({ resources: [{ name: "one", uri: "file:///1" }], nextCursor: request.params?.cursor ?? "start", own: true }));
  server.server.oninitialized = () => note(`initialized: ${JSON.stringify([server.server.getClientCapabilities(), server.server.getClientVersion()])}`);
  server.server.onerror = (e) => note(`error: ${e.message}`);
  server.server.onclose = () => note("closed");
  return { server, tools };
}
