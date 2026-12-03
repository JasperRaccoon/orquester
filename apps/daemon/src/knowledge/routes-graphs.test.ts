/**
 * The graph file routes (export/import spec): they are the user's, the upload is a raw body the
 * route streams to the scratch path it was given and removes, and an export's scratch file is gone
 * once it is sent. The files themselves are `transfer/graph-file.test.ts`'s; the whole trip between
 * two servers is `e2e-tools.test.ts`'s.
 */

import assert from "node:assert/strict";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import Fastify from "fastify";
import { MAX_UPLOAD_BYTES, knowledgeRoutes, type ImportKnowledgeGraphResponse } from "@orquester/api";

import { registerKnowledgeGraphRoutes } from "./routes-graphs.ts";
import { silentLogger } from "./search/test-fakes.ts";
import { KnowledgeError } from "./store/errors.ts";

async function setup(t: TestContext, options: { enabled?: boolean; importFails?: KnowledgeError } = {}) {
  const dir = await mkdtemp(join(tmpdir(), "kg-routes-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const seen = { exports: [] as string[], uploads: [] as string[] };
  const app = Fastify();
  // The daemon stamps `request.principal` server-side; the test reads it off a header.
  app.decorateRequest("principal", null);
  app.addHook("onRequest", async (request) => {
    const thread = request.headers["x-test-agent"];
    (request as { principal?: unknown }).principal = typeof thread === "string" ? { kind: "agent", threadId: thread, projectPath: "" } : { kind: "user" };
  });
  registerKnowledgeGraphRoutes(app, {
    settings: { enabled: () => options.enabled ?? true },
    list: async () => ({ graphs: [], defaultGraphId: null }),
    create: async () => assert.fail("not called"),
    update: async () => assert.fail("not called"),
    remove: async () => assert.fail("not called"),
    exportGraph: async (id) => {
      seen.exports.push(id);
      const path = join(dir, "export.zip");
      await writeFile(path, "zip bytes of the graph");
      return { fileName: "Contratos ñ.orquester-graph.zip", path, bytes: 22, discard: () => rm(path, { force: true }) };
    },
    uploadPath: async () => join(dir, "upload.part"),
    importGraph: async (file) => {
      seen.uploads.push(await readFile(file, "utf8"));
      if (options.importFails) throw options.importFails;
      return { graph: { id: "kg_bbbbbbbbbb", name: "Legal" }, imported: { entries: 2, collections: 1, concepts: 3 } } as unknown as ImportKnowledgeGraphResponse;
    },
    logger: silentLogger()
  });
  t.after(() => app.close());
  return { app, dir, seen };
}

const upload = (payload: string, headers: Record<string, string> = {}) => ({
  method: "POST" as const,
  url: knowledgeRoutes.graphImport,
  headers: { "content-type": "application/octet-stream", ...headers },
  payload: Buffer.from(payload)
});

test("exporting a graph answers its file as a download and leaves no scratch file", async (t) => {
  const { app, dir, seen } = await setup(t);
  const res = await app.inject({ method: "GET", url: knowledgeRoutes.graphExport("kg_aaaaaaaaaa") });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body, "zip bytes of the graph");
  assert.deepEqual(
    { type: res.headers["content-type"], length: res.headers["content-length"], cache: res.headers["cache-control"] },
    { type: "application/zip", length: "22", cache: "no-store" }
  );
  assert.equal(res.headers["content-disposition"], `attachment; filename="Contratos _.orquester-graph.zip"; filename*=UTF-8''Contratos%20%C3%B1.orquester-graph.zip`);
  assert.deepEqual(seen.exports, ["kg_aaaaaaaaaa"]);
  assert.deepEqual(await readdir(dir), []);
});

test("importing a graph streams the raw body to the scratch path, answers 201 with the new graph, and removes the upload whatever happens", async (t) => {
  const ok = await setup(t);
  const res = await ok.app.inject(upload("the graph file"));
  assert.equal(res.statusCode, 201);
  assert.deepEqual(res.json(), { graph: { id: "kg_bbbbbbbbbb", name: "Legal" }, imported: { entries: 2, collections: 1, concepts: 3 } });
  assert.deepEqual(ok.seen.uploads, ["the graph file"]);
  assert.deepEqual(await readdir(ok.dir), []);

  const refused = await setup(t, { importFails: new KnowledgeError("KNOWLEDGE_INVALID", "The graph file was refused: it is not a graph exported from Orquester's Knowledge tab.") });
  const bad = await refused.app.inject(upload("my notes"));
  assert.deepEqual({ status: bad.statusCode, body: bad.json() }, { status: 400, body: { code: "KNOWLEDGE_INVALID", message: "The graph file was refused: it is not a graph exported from Orquester's Knowledge tab." } });
  assert.deepEqual(await readdir(refused.dir), []);
});

test("export and import are the user's: an agent chat is refused before anything is read or written, as is a body that is not a raw file", async (t) => {
  const { app, dir, seen } = await setup(t);
  const agent = { "x-test-agent": "thread-1" };
  const exported = await app.inject({ method: "GET", url: knowledgeRoutes.graphExport("kg_aaaaaaaaaa"), headers: agent });
  assert.deepEqual({ status: exported.statusCode, code: exported.json().code }, { status: 403, code: "KNOWLEDGE_INVALID" });
  const imported = await app.inject(upload("the graph file", agent));
  assert.deepEqual({ status: imported.statusCode, code: imported.json().code, connection: imported.headers.connection }, { status: 403, code: "KNOWLEDGE_INVALID", connection: "close" });
  const json = await app.inject({ method: "POST", url: knowledgeRoutes.graphImport, payload: { file: "base64…" } });
  assert.deepEqual({ status: json.statusCode, message: json.json().message }, { status: 415, message: "Send the graph file as an application/octet-stream body." });
  // A file declared larger than an upload may be is refused before a byte of it is read.
  const tooLarge = await app.inject(upload("x", { "content-length": String(MAX_UPLOAD_BYTES + 1) }));
  assert.deepEqual({ status: tooLarge.statusCode, code: tooLarge.json().code, connection: tooLarge.headers.connection }, { status: 413, code: "KNOWLEDGE_TOO_LARGE", connection: "close" });
  assert.deepEqual(seen, { exports: [], uploads: [] });
  assert.deepEqual(await readdir(dir), []);

  const off = await setup(t, { enabled: false });
  assert.equal((await off.app.inject({ method: "GET", url: knowledgeRoutes.graphExport("kg_aaaaaaaaaa") })).json().code, "KNOWLEDGE_DISABLED");
  assert.equal((await off.app.inject(upload("the graph file"))).json().code, "KNOWLEDGE_DISABLED");
  assert.deepEqual(off.seen, { exports: [], uploads: [] });
});
