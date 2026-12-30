import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import { COMPOSER_DRAFT_CHANGED, composerDraftRoutes, type ComposerDraftRecord } from "@orquester/api";
import Fastify from "fastify";
import { ComposerDraftsService, publishComposerDraftEvents, registerComposerDraftRoutes } from "./composer-drafts.ts";
import { tempDir } from "./fs-testing.ts";

const quiet = { warn: () => {}, error: () => {} };
const image = { type: "image", id: "att-1", name: "shot.png", mimeType: "image/png", sizeBytes: 3, path: "/t/shot.png" };

async function harness(t: TestContext) {
  // Before the folder goes (hooks run in the order they are added).
  t.after(() => service.flush());
  const file = join(await tempDir(t), "composer-drafts.json");
  const service = new ComposerDraftsService(file, quiet);
  await service.load();
  const events: ComposerDraftRecord[] = [];
  publishComposerDraftEvents(service, { publish: (_channel, type, payload) => void (type === COMPOSER_DRAFT_CHANGED && events.push(payload as ComposerDraftRecord)) });
  const app = Fastify();
  t.after(() => app.close());
  registerComposerDraftRoutes(app, { service, isChatSession: (id) => id === "chat" });
  const put = async (session: string, body: Record<string, unknown>) => {
    const answer = await app.inject({ method: "PUT", url: composerDraftRoutes.draft(session), payload: { base: 0, clientId: "pc", text: "", attachments: [], quotes: [], ...body } });
    return { status: answer.statusCode, body: answer.json() };
  };
  const list = async () => (await app.inject({ method: "GET", url: composerDraftRoutes.list })).json().drafts as ComposerDraftRecord[];
  return { file, service, events, put, list };
}

test("a draft written on one device is read, announced and kept with its files for the others", async (t) => {
  const { file, service, events, put, list } = await harness(t);
  const saved = await put("chat", { text: "[Image #1] fix", attachments: [image], quotes: [{ id: "q", text: "that" }] });
  assert.equal(saved.status, 200);
  assert.ok(saved.body.revision > 0);
  assert.deepEqual(await list(), [saved.body]);
  assert.deepEqual(events, [saved.body]);

  await service.flush();
  const restarted = new ComposerDraftsService(file, quiet);
  await restarted.load();
  assert.deepEqual(restarted.list(), [saved.body]);
});

test("a write over an older revision is refused with the draft as it is", async (t) => {
  const { put } = await harness(t);
  const first = await put("chat", { text: "one" });
  const second = await put("chat", { text: "one two", base: first.body.revision, clientId: "phone" });
  assert.ok(second.body.revision > first.body.revision);
  const late = await put("chat", { text: "one three", base: first.body.revision });
  assert.equal(late.status, 409);
  assert.deepEqual(late.body.current, second.body);
  // The same write again (its answer was lost) is no conflict.
  assert.deepEqual(await put("chat", { text: "one two", base: first.body.revision, clientId: "phone" }), second);
});

test("a cleared draft stays, empty, so the other devices learn it; a closed chat's goes", async (t) => {
  const { service, put, list } = await harness(t);
  const first = await put("chat", { text: "sent" });
  const cleared = await put("chat", { base: first.body.revision });
  assert.deepEqual((await list()).map(({ text, revision }) => ({ text, revision })), [{ text: "", revision: cleared.body.revision }]);
  service.delete("chat");
  assert.deepEqual(await list(), []);
  assert.ok((await put("chat", { text: "again" })).body.revision > cleared.body.revision);
});

test("a chat that is not there and a body that is no draft are refused", async (t) => {
  const { put, list } = await harness(t);
  assert.equal((await put("gone", { text: "x" })).status, 404);
  assert.equal((await put("chat", { text: 5 })).status, 400);
  assert.equal((await put("chat", { attachments: [{ id: "x" }] })).status, 400);
  assert.deepEqual(await list(), []);
});

test("what this build cannot read in the file is written back", async (t) => {
  const file = join(await tempDir(t), "composer-drafts.json");
  const odd = { sessionId: "future", shape: 2 };
  await writeFile(file, JSON.stringify({ version: 1, drafts: [odd], later: true }));
  const service = new ComposerDraftsService(file, quiet);
  await service.load();
  service.put("chat", { base: 0, clientId: "pc", text: "x", attachments: [], quotes: [] });
  await service.flush();
  const written = JSON.parse(await readFile(file, "utf8"));
  assert.deepEqual(written.drafts[1], odd);
  assert.equal(written.later, true);
});
