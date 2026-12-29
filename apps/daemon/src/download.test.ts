import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import Fastify from "fastify";
import { sendFolderZip } from "./download.ts";

test("a folder is not zipped for a client that left before its download started", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-download-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const app = Fastify();
  t.after(() => app.close());
  const seen = await new Promise((resolve) => {
    app.get("/", async (request, reply) => {
      request.raw.destroy();
      const taken = sendFolderZip(request, reply, dir, "folder");
      resolve({ taken, sent: reply.sent, started: reply.raw.headersSent });
    });
    app.inject("/").catch(() => undefined);
  });
  assert.deepEqual(seen, { taken: true, sent: true, started: false });
});
