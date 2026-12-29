/**
 * Thread store durability: the sequence, the torn trailing line,
 * a corrupt `meta.json`, one bad thread never touching another, the atomic
 * head checkpoint, the receipt ring and the attachment rules.
 */

import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import fsSync from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import { Readable } from "node:stream";
import * as path from "node:path";
import test from "node:test";

import type { AttachmentRef, ThreadHead, ThreadLineage } from "@orquester/api/agent-chat";
import { foldThread } from "@orquester/api/agent-chat";

// The store's layout under its own `rootDir` (`@orquester/config`'s helpers
// take the APPDIR; `rootDir` is already `<appdir>/daemon/agent`).
const metaPath = (root: string, id: string): string => path.join(threadDir(root, id), "meta.json");
const attachmentsDirOf = (root: string, id: string): string =>
  path.join(threadDir(root, id), "attachments");
const receiptsPathOf = (root: string): string => path.join(root, "receipts.json");

import type { AppendableDomainEvent } from "../services.ts";
import { createThreadStore } from "./index.ts";
import { countingIds, created, eventsPathOf, fixedClock, hoursFromNow, tempRoot, threadDir } from "./testing.ts";

function message(threadId: string, id: string, attachments?: AttachmentRef[]): AppendableDomainEvent {
  return {
    eventId: `e-${id}`,
    threadId,
    type: "thread.message-sent",
    payload: {
      messageId: id,
      role: "user",
      text: id,
      streaming: false,
      turnId: null,
      ...(attachments !== undefined ? { attachments } : {})
    },
    occurredAt: "2026-01-01T00:00:01.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {}
  } as AppendableDomainEvent;
}

function activityEvent(id: string, payload: unknown): AppendableDomainEvent {
  return {
    eventId: `e-${id}`,
    threadId: "t1",
    type: "thread.activity-appended",
    payload: {
      activity: {
        kind: "activity",
        id,
        tone: "tool",
        activityKind: "tool.completed",
        summary: "tool",
        payload,
        turnId: null,
        createdAt: "2026-01-01T00:00:01.000Z",
        updatedAt: "2026-01-01T00:00:01.000Z"
      }
    },
    occurredAt: "2026-01-01T00:00:01.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {}
  } as AppendableDomainEvent;
}

test("append stamps a per-thread monotonic seq and returns what it persisted", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());

  const first = await store.append({ threadId: "t1", events: [created(), message("t1", "m1")] });
  assert.deepEqual(first.events.map((event) => event.seq), [1, 2]);
  assert.equal(first.seq, 2);

  // A second thread starts its own sequence at 1 — there is no global order.
  const other = await store.append({ threadId: "t2", events: [created("t2")] });
  assert.equal(other.seq, 1);

  const tail = await store.readAll("t1");
  assert.deepEqual(tail.events.map((event) => event.seq), [1, 2]);
  assert.equal(tail.truncated, false);
});

test("concurrent appends never reuse a sequence", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });

  const results = await Promise.all(
    Array.from({ length: 25 }, (_unused, index) =>
      store.append({ threadId: "t1", events: [message("t1", `m${index}`)] })
    )
  );
  const seqs = results.map((result) => result.seq).sort((a, b) => a - b);
  assert.deepEqual(seqs, Array.from({ length: 25 }, (_unused, index) => index + 2));

  const tail = await store.readAll("t1");
  assert.equal(tail.events.length, 26);
  assert.equal(tail.seq, 26);
});

test("a first-touch read racing a first-touch append never re-uses a seq", async (t) => {
  // A thread marked loaded before its disk reads would answer `seq: 0` to a racing read, and the
  // append would re-use sequences; `readLog` then truncates at the duplicate for good.
  const rootDir = await tempRoot();
  const first = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => first.close());
  await first.append({
    threadId: "t1",
    events: [created(), message("t1", "m1"), message("t1", "m2")]
  });
  await first.drain();

  // A fresh instance: nothing is loaded, so both calls race the first load.
  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const [, appended] = await Promise.all([
    reopened.readAll("t1"),
    reopened.append({ threadId: "t1", events: [message("t1", "m3")] })
  ]);
  await reopened.drain();

  assert.equal(appended.seq, 4, "the append must continue the existing sequence");

  const onDisk = (await fs.readFile(eventsPathOf(rootDir, "t1"), "utf8"))
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => (JSON.parse(line) as { seq: number }).seq);
  assert.deepEqual(onDisk, [1, 2, 3, 4]);

  const tail = await reopened.readAll("t1");
  assert.equal(tail.truncated, false, "a duplicate seq would truncate the thread permanently");
  assert.equal(tail.events.length, 4);
});

test("an event type from a NEWER host folds inertly and never truncates", async (t) => {
  // the thread log is outside every rollback — events appended by a newer
  // host stay on disk and the older host must still fold them. A closed type
  // enum made a new event type indistinguishable from a malformed line, so an
  // older host silently dropped the whole tail after it.
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created(), message("t1", "m1")] });
  await store.drain();

  // A future build appends a type this build has never heard of, then carries
  // on writing events this build DOES know.
  const future = {
    seq: 3,
    eventId: "e-future",
    threadId: "t1",
    type: "thread.snoozed",
    payload: { until: "2027-01-01T00:00:00.000Z", nested: { anything: true } },
    occurredAt: "2026-01-01T00:00:03.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {}
  };
  const after = {
    seq: 4,
    eventId: "e-after",
    threadId: "t1",
    type: "thread.message-sent",
    payload: {
      messageId: "m2",
      role: "user",
      text: "written after the unknown event",
      streaming: false,
      turnId: null
    },
    occurredAt: "2026-01-01T00:00:04.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {}
  };
  await fs.appendFile(
    eventsPathOf(rootDir, "t1"),
    `${JSON.stringify(future)}\n${JSON.stringify(after)}\n`
  );

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const tail = await reopened.readAll("t1");
  assert.equal(tail.truncated, false, "an unknown type is decodable, not malformed");
  assert.deepEqual(tail.events.map((event) => event.seq), [1, 2, 3, 4]);
  assert.equal(tail.seq, 4);
  assert.equal(reopened.threadError("t1"), null, "a future event does not mark the thread error");

  // The events after it still reach the fold.
  const state = foldThread(tail.events);
  assert.ok(
    state.items.some((item) => item.id === "m2"),
    "the tail after an unknown event must still fold"
  );
  // …and the unknown event itself changes nothing but the sequence floor.
  assert.equal(state.seq, 4);
  assert.equal(state.head?.seq, 4);

  // The next append continues the sequence rather than re-using 3 or 4.
  const appended = await reopened.append({ threadId: "t1", events: [message("t1", "m3")] });
  assert.equal(appended.seq, 5);
});

test("an unknown type as the LAST line still seeds seq, so no append re-uses it", async (t) => {
  // `append` stamps from the seeded sequence, so an unknown last line must count towards it or its
  // number is used twice.
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created(), message("t1", "m1")] });
  await store.drain();

  await fs.appendFile(
    eventsPathOf(rootDir, "t1"),
    `${JSON.stringify({
      seq: 3,
      eventId: "e-future",
      threadId: "t1",
      type: "thread.pinned",
      payload: {},
      occurredAt: "2026-01-01T00:00:03.000Z",
      commandId: null,
      causationEventId: null,
      metadata: {}
    })}\n`
  );

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const appended = await reopened.append({ threadId: "t1", events: [message("t1", "m2")] });
  assert.equal(appended.seq, 4, "the sequence must continue past the unknown event");

  const onDisk = (await fs.readFile(eventsPathOf(rootDir, "t1"), "utf8"))
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => (JSON.parse(line) as { seq: number }).seq);
  assert.deepEqual(onDisk, [1, 2, 3, 4], "no sequence is re-used");
  assert.equal((await reopened.readAll("t1")).truncated, false);
});

test("genuinely malformed lines still truncate — the rule is unchanged", async (t) => {
  // Not JSON at all, and a JSON object missing the envelope's own fields:
  // both are corruption, not a newer build.
  for (const bad of ['{"seq":2,"type":', JSON.stringify({ seq: 2, type: "thread.deleted" })]) {
    const rootDir2 = await tempRoot();
    const s2 = createThreadStore({ rootDir: rootDir2, clock: fixedClock(), idGen: countingIds() });
    t.after(() => s2.close());
    await s2.append({ threadId: "t1", events: [created()] });
    await s2.drain();
    await fs.appendFile(eventsPathOf(rootDir2, "t1"), `${bad}\n`);
    const reopened = createThreadStore({
      rootDir: rootDir2,
      clock: fixedClock(),
      idGen: countingIds()
    });
    t.after(() => reopened.close());
    const tail = await reopened.readAll("t1");
    assert.equal(tail.truncated, true, bad);
    assert.equal(tail.events.length, 1, bad);
  }
});

test("a malformed middle line truncates the fold at that point", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created(), message("t1", "m1")] });
  await store.drain();

  const eventsPath = eventsPathOf(rootDir, "t1");
  const contents = await fs.readFile(eventsPath, "utf8");
  const lines = contents.split("\n").filter((line) => line.length > 0);
  await fs.writeFile(eventsPath, `${lines[0]}\nnot json\n${lines[1]}\n`);

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const tail = await reopened.readAll("t1");
  assert.equal(tail.events.length, 1, "everything after the bad line is dropped");
  assert.equal(tail.truncated, true);
});

test("a thread whose meta.json is corrupt is marked error and still readable", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "bad", events: [created("bad")] });
  await store.append({ threadId: "good", events: [created("good")] });
  await store.saveHead({
    ...(await headOf(store, "bad")),
    title: "Bad"
  });
  await store.drain();
  await fs.writeFile(metaPath(rootDir, "bad"), "{ not json");

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  assert.equal(await reopened.loadHead("bad"), null);
  assert.match(reopened.threadError("bad") ?? "", /meta\.json/);
  // The other thread is untouched: one bad directory never spreads.
  assert.equal(reopened.threadError("good"), null);
  const good = await reopened.readAll("good");
  assert.equal(good.events.length, 1);
  assert.equal(good.truncated, false);
  // And the bad thread's LOG is still the record.
  const bad = await reopened.readAll("bad");
  assert.equal(bad.events.length, 1);
});

test("everyone who asks while a thread is read again gets that read's answer", async (t) => {
  const rootDir = await tempRoot();
  await fs.mkdir(metaPath(rootDir, "t1"), { recursive: true });
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.loadHead("t1");

  let ended = false;
  const answers = [store.rereadThread("t1").finally(() => { ended = true; })];
  while (!ended) {
    answers.push(store.rereadThread("t1"));
    await new Promise((resolve) => setImmediate(resolve));
  }
  for (const answer of await Promise.all(answers)) {
    assert.match(answer ?? "", /meta\.json is unreadable/);
  }
});

test("a second read asked for before the thread is loaded does not answer for a later one", async (t) => {
  const rootDir = await tempRoot();
  await fs.mkdir(metaPath(rootDir, "t1"), { recursive: true });
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.loadHead("t1", { seedRuntime: false });
  assert.match((await store.rereadThread("t1")) ?? "", /meta\.json is unreadable/);

  await fs.rmdir(metaPath(rootDir, "t1"));
  await store.loadHead("t1");
  assert.equal(await store.rereadThread("t1"), null);
});

test("a head saved after a failed read of meta.json keeps the fork's strategy it could not read", async (t) => {
  const rootDir = await tempRoot();
  const writer = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => writer.close());
  await writer.append({ threadId: "t1", events: [created()] });
  const head = await headOf(writer, "t1");
  await writer.saveHead({ ...head, forkStrategy: "transcript" });

  const file = metaPath(rootDir, "t1");
  await fs.rename(file, `${file}.aside`);
  await fs.mkdir(file);
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.loadHead("t1");
  await assert.rejects(store.saveHead({ ...head, title: "Too early" }), /meta\.json is unreadable/);

  await fs.rmdir(file);
  await fs.rename(`${file}.aside`, file);
  await store.saveHead({ ...head, title: "First" });
  await store.saveHead({ ...head, title: "Second" });
  const saved = JSON.parse(await fs.readFile(file, "utf8"));
  assert.equal(saved.title, "Second");
  assert.equal(saved.forkStrategy, "transcript");
});

test("a meta.json that does not match the schema marks the thread error", async (t) => {
  const rootDir = await tempRoot();
  await fs.mkdir(threadDir(rootDir, "t1"), { recursive: true });
  await fs.writeFile(
    metaPath(rootDir, "t1"),
    JSON.stringify({ id: "t1", adapter: "not-an-adapter" })
  );
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  assert.equal(await store.loadHead("t1"), null);
  assert.match(store.threadError("t1") ?? "", /schema/);
});

test("a metadata-only head read never scans a malformed event log", async (t) => {
  const rootDir = await tempRoot();
  const writer = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => writer.close());
  await writer.append({ threadId: "t1", events: [created()] });
  const head = await headOf(writer, "t1");
  await writer.saveHead(head);
  await writer.drain();
  writer.close();
  await fs.appendFile(eventsPathOf(rootDir, "t1"), "{malformed}\n");

  const reader = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reader.close());
  const loaded = await reader.loadHead("t1", { seedRuntime: false });

  assert.equal(loaded?.id, "t1");
  assert.equal(reader.threadError("t1"), null, "events.ndjson was not inspected");
  reader.close();
});

test("a metadata-only head read never rolls a seeded thread's head back to meta.json", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  await store.saveHead(await headOf(store, "t1"));
  // Between two checkpoints the seeded head moves on and meta.json does not.
  await store.append({ threadId: "t1", events: [message("t1", "m1")] });
  await store.drain();
  const onDisk = JSON.parse(
    await fs.readFile(path.join(threadDir(rootDir, "t1"), "meta.json"), "utf8")
  ) as ThreadHead;
  assert.equal(onDisk.seq, 1);

  const metaOnly = await store.loadHead("t1", { seedRuntime: false });

  assert.equal(metaOnly?.seq, 2, "the seeded head answers, not the older file");
  assert.equal((await headOf(store, "t1")).seq, 2, "and the seeded head is left as it was");
  store.close();
});

async function headOf(
  store: ReturnType<typeof createThreadStore>,
  threadId: string
): Promise<ThreadHead> {
  const head = await store.loadHead(threadId);
  assert.ok(head, `no head for ${threadId}`);
  return head;
}

test("meta.json is checkpointed every 50 events", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  await store.drain();

  const meta = metaPath(rootDir, "t1");
  await assert.rejects(fs.stat(meta), { code: "ENOENT" }, "nothing is written before the checkpoint threshold");

  await store.append({
    threadId: "t1",
    events: Array.from({ length: 49 }, (_, i) => message("t1", `m${i}`))
  });
  await store.append({ threadId: "t1", events: [message("t1", "m49")] });
  await store.drain();

  const written = JSON.parse(await fs.readFile(meta, "utf8")) as ThreadHead;
  assert.equal(written.id, "t1");
  assert.equal(written.seq, 50, "the checkpoint fires ON the 50th event");
});

test("the Agent Profile is rebuilt from the log alone: meta.json and state.json are caches", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const withProfile = created();
  (withProfile.payload as { profileId?: string; profileRevision?: string }).profileId = "p1";
  (withProfile.payload as { profileId?: string; profileRevision?: string }).profileRevision = "3";
  const meta = (payload: Record<string, unknown>, id: string): AppendableDomainEvent =>
    ({
      eventId: id,
      threadId: "t1",
      type: "thread.meta-updated",
      payload,
      occurredAt: "2026-01-01T00:00:02.000Z",
      commandId: null,
      causationEventId: null,
      metadata: {}
    }) as AppendableDomainEvent;
  await store.append({ threadId: "t1", events: [withProfile, meta({ title: "Renamed" }, "e-rename")] });
  assert.equal((await headOf(store, "t1")).profileId, "p1", "the store's own projection");
  await store.append({ threadId: "t1", events: [meta({ profileId: "p2", profileRevision: "1" }, "e-switch")] });
  assert.equal((await headOf(store, "t1")).profileId, "p2");
  await store.drain();
  await store.close();

  // Every cache gone: the next store has only `events.ndjson`.
  await fs.rm(metaPath(rootDir, "t1"), { force: true });
  await fs.rm(path.join(path.dirname(metaPath(rootDir, "t1")), "state.json"), { force: true });
  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  assert.equal(foldThread((await reopened.readAll("t1")).events).head?.profileId, "p2");

  await reopened.append({ threadId: "t1", events: [meta({ profileId: "" }, "e-global")] });
  assert.equal("profileId" in foldThread((await reopened.readAll("t1")).events).head!, false, "\"\" is Global");
});

test("the store's own projection keeps a forked chat's lineage", async (t) => {
  const store = createThreadStore({ rootDir: await tempRoot(), clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const lineage: ThreadLineage = { parentThreadId: "t0", relation: "fork", createdAt: "2026-01-01T00:00:00.000Z" };
  const forked = created();
  Object.assign(forked.payload, { lineage });
  await store.append({ threadId: "t1", events: [forked, message("t1", "m1")] });
  assert.deepEqual((await headOf(store, "t1")).lineage, lineage);
});

test("saveHead wins over the store's own projection and survives a reopen", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  const head = await headOf(store, "t1");
  const marker = { turnId: "T-9", prepared: true, markedAt: "2026-09-27T08:00:00.000Z" };
  await store.saveHead({ ...head, continueAfterRestart: marker });
  await store.drain();

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const loaded = await headOf(reopened, "t1");
  // The stamp too: `meta.json` is parsed by a zod object, which drops
  // a key it does not list, and a marker that lost its stamp could never
  // continue a turn the host's own teardown settled.
  assert.deepEqual(loaded.continueAfterRestart, marker);
});

test("goal-resume and goal-hold markers survive appends and a reopen, and clear explicitly", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  await store.saveHead({ ...(await headOf(store, "t1")), resumeGoalAfterRestart: true, goalHeldForHandover: true });
  // The store's own projection carries it forward across appends — no domain
  // event names it, so only a `saveHead` may move it.
  await store.append({ threadId: "t1", events: [message("t1", "m1")] });
  assert.equal((await headOf(store, "t1")).resumeGoalAfterRestart, true);
  assert.equal((await headOf(store, "t1")).goalHeldForHandover, true);
  await store.drain();
  store.close();

  // The boot candidate check reads meta.json alone, like `isOrphanedHead`.
  const metaOnly = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => metaOnly.close());
  const persisted = await metaOnly.loadHead("t1", { seedRuntime: false });
  assert.equal(persisted?.resumeGoalAfterRestart, true);
  assert.equal(persisted?.goalHeldForHandover, true);
  metaOnly.close();

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const loaded = await headOf(reopened, "t1");
  assert.equal(loaded.resumeGoalAfterRestart, true);
  assert.equal(loaded.goalHeldForHandover, true);
  // Cleared by the next head save that omits it.
  const { resumeGoalAfterRestart: _resume, ...heldOnly } = loaded;
  void _resume;
  await reopened.saveHead(heldOnly);
  await reopened.drain();
  reopened.close();
  const after = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => after.close());
  assert.equal((await headOf(after, "t1")).resumeGoalAfterRestart, undefined);
  assert.equal((await headOf(after, "t1")).goalHeldForHandover, true);
  const { goalHeldForHandover: _hold, ...cleared } = heldOnly;
  void _hold;
  await after.saveHead(cleared);
  await after.drain();
  const final = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => final.close());
  assert.equal((await headOf(final, "t1")).resumeGoalAfterRestart, undefined);
  assert.equal((await headOf(final, "t1")).goalHeldForHandover, undefined);
  after.close();
});

test("a failing ref cleanup aborts the delete rather than orphaning refs", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({
    rootDir,
    clock: fixedClock(),
    idGen: countingIds(),
    deleteThreadRefs: async () => {
      throw new Error("git is busy");
    }
  });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  await assert.rejects(store.deleteThread("t1"), /git is busy/);
  // Still whole, so the delete can be retried.
  await fs.stat(threadDir(rootDir, "t1"));
  assert.deepEqual(await store.listThreads(), ["t1"]);
});

test("listThreads names every directory on disk; deleteThread removes one whole", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "a", events: [created("a")] });
  await store.append({ threadId: "b", events: [created("b")] });
  await store.drain();
  assert.deepEqual(await store.listThreads(), ["a", "b"]);

  await store.deleteThread("a");
  assert.deepEqual(await store.listThreads(), ["b"]);
  await assert.rejects(fs.stat(threadDir(rootDir, "a")));
});

test("a raw frame that comes after the delete does not make the directory again", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "a", events: [created("a")] });
  await store.deleteThread("a");
  store.logRawFrame("a", { type: "late" });
  await store.drain();
  assert.deepEqual(await store.listThreads(), []);

  // The same id created again is logged as any other.
  await store.append({ threadId: "a", events: [created("a")] });
  store.logRawFrame("a", { type: "first" });
  await store.drain();
  await fs.stat(path.join(threadDir(rootDir, "a"), "raw.ndjson"));
});

// --- receipts --------------------------------------------------------------

test("a receipt is written with the events and replays their sequence", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const result = await store.append({
    threadId: "t1",
    events: [created(), message("t1", "m1")],
    receipt: {
      commandId: "cmd-1",
      threadId: "t1",
      status: "accepted",
      acceptedAt: "2026-01-01T00:00:00.000Z"
    }
  });
  await store.drain();

  const receipt = await store.getReceipt("cmd-1");
  assert.equal(receipt?.seq, result.seq);
  assert.equal(receipt?.status, "accepted");
  assert.equal(receipt?.threadId, "t1");

  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  assert.equal((await reopened.getReceipt("cmd-1"))?.seq, result.seq);
  assert.equal(await reopened.getReceipt("never-seen"), null);
});

test("an append whose receipt cannot be written still succeeds, and the next write carries the receipt", async (t) => {
  const rootDir = await tempRoot();
  const warnings: string[] = [];
  const store = createThreadStore({
    rootDir,
    clock: fixedClock(),
    idGen: countingIds(),
    logger: { warn: (text) => warnings.push(text) }
  });
  t.after(() => store.close());
  const accepted = (commandId: string) => ({
    commandId,
    threadId: "t1",
    status: "accepted" as const,
    acceptedAt: "2026-01-01T00:00:00.000Z"
  });
  assert.equal(await store.getReceipt("cmd-1"), null);
  // A directory in the file's place: no rename over it succeeds.
  await fs.mkdir(receiptsPathOf(rootDir));

  const result = await store.append({ threadId: "t1", events: [created()], receipt: accepted("cmd-1") });
  assert.deepEqual(result.events.map((event) => event.seq), [1]);
  assert.equal((await headOf(store, "t1")).seq, 1);
  assert.equal((await store.getReceipt("cmd-1"))?.seq, 1);
  assert.deepEqual(warnings, ["agent-host: an append's receipt could not be written"]);

  await fs.rmdir(receiptsPathOf(rootDir));
  await store.append({ threadId: "t1", events: [message("t1", "m1")], receipt: accepted("cmd-2") });
  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  assert.equal((await reopened.getReceipt("cmd-1"))?.seq, 1);
  assert.equal((await reopened.getReceipt("cmd-2"))?.seq, 2);
});

test("a rejected receipt is persisted too, so a retry replays the rejection", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.putReceipt({
    commandId: "cmd-bad",
    threadId: "t1",
    seq: 0,
    status: "rejected",
    acceptedAt: "2026-01-01T00:00:00.000Z",
    error: { code: "TURN_ACTIVE", message: "a turn is already running" }
  });
  await store.drain();
  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  const receipt = await reopened.getReceipt("cmd-bad");
  assert.equal(receipt?.status, "rejected");
  assert.equal(receipt?.error?.code, "TURN_ACTIVE");
});

test("the receipt ring evicts oldest-first at 500", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const receipt = (i: number) => ({
    commandId: `cmd-${i}`,
    threadId: "t1",
    seq: i,
    status: "accepted" as const,
    acceptedAt: "2026-01-01T00:00:00.000Z"
  });
  await fs.writeFile(receiptsPathOf(rootDir), JSON.stringify({
    version: 1, receipts: Array.from({ length: 500 }, (_, i) => receipt(i))
  }));
  await store.putReceipt(receipt(500));
  await store.putReceipt(receipt(501));
  await store.drain();
  assert.equal(await store.getReceipt("cmd-0"), null, "the oldest are gone");
  assert.equal(await store.getReceipt("cmd-1"), null);
  assert.equal((await store.getReceipt("cmd-2"))?.seq, 2);
  assert.equal((await store.getReceipt("cmd-501"))?.seq, 501);

  const onDisk = JSON.parse(await fs.readFile(receiptsPathOf(rootDir), "utf8")) as {
    receipts: unknown[];
  };
  assert.equal(onDisk.receipts.length, 500);
  const reopened = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => reopened.close());
  assert.equal(await reopened.getReceipt("cmd-1"), null);
  assert.equal((await reopened.getReceipt("cmd-501"))?.seq, 501);
});

test("an unreadable receipts file costs at most a replayed command, never a thread", async (t) => {
  const rootDir = await tempRoot();
  await fs.mkdir(rootDir, { recursive: true });
  await fs.writeFile(receiptsPathOf(rootDir), "}}} not json");
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  assert.equal(await store.getReceipt("cmd-1"), null);
  const result = await store.append({
    threadId: "t1",
    events: [created()],
    receipt: {
      commandId: "cmd-1",
      threadId: "t1",
      status: "accepted",
      acceptedAt: "2026-01-01T00:00:00.000Z"
    }
  });
  assert.equal((await store.getReceipt("cmd-1"))?.seq, result.seq);
});

// --- attachments -----------------------------------------------------------

async function writeSource(dir: string, name: string, bytes: number): Promise<string> {
  await fs.mkdir(dir, { recursive: true });
  const filePath = path.join(dir, name);
  await fs.writeFile(filePath, "");
  await fs.truncate(filePath, bytes);
  return filePath;
}

test("putAttachment copies the file, names the thread in the id and stats the size", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const source = await writeSource(path.join(rootDir, "src"), "shot.PNG", 64);

  const ref = await store.putAttachment({
    threadId: "t1",
    name: "shot.PNG",
    mimeType: "IMAGE/PNG",
    sourcePath: source
  });
  assert.equal(ref.type, "image");
  assert.equal(ref.sizeBytes, 64);
  assert.ok(ref.id.startsWith("t1-"), `id ${ref.id} names its thread`);

  const resolved = await store.resolveAttachment("t1", ref.id);
  // The reply names the absolute path the composer puts in the prompt.
  assert.equal(ref.path, resolved);
  assert.equal(path.dirname(resolved), attachmentsDirOf(rootDir, "t1"));
  assert.equal(path.basename(resolved), `${ref.id.slice(0, -"-png".length)}.png`, "the extension is not doubled");

  // Copied, not linked: editing the delivered file must not touch the source.
  await fs.writeFile(resolved, Buffer.alloc(8, 2));
  assert.equal((await fs.stat(source)).size, 64);
});

test("an attachment stored after its thread's deletion is refused and makes no folder", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const source = await writeSource(path.join(rootDir, "src"), "shot.png", 64);
  const put = (threadId: string, name: string) => store.putAttachment({ threadId, name, mimeType: "image/png", sourcePath: source });
  const missing = { code: "THREAD_NOT_FOUND", message: "Thread 't1' was not found." };

  await put("t1", "before.png");
  // One already asked for as the deletion starts, one after it.
  const deletion = store.deleteThread("t1");
  await Promise.all([deletion, assert.rejects(put("t1", "during.png"), missing)]);
  await assert.rejects(put("t1", "after.png"), missing);
  await store.putAttachment({ threadId: "t2", name: "page.html", mimeType: "text/html", sourcePath: source });
  await assert.rejects(store.copyPages!("t2", "t1", () => true), missing);
  await assert.rejects(fs.stat(path.join(rootDir, "threads", "t1")), { code: "ENOENT" });
});

test("resolveAttachment reads legacy ids without an extension suffix", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const id = "t1-3f2504e0-4f89-41d3-9a0c-0305e82c3301";
  const directory = attachmentsDirOf(rootDir, "t1");
  await fs.mkdir(directory, { recursive: true });
  await fs.writeFile(path.join(directory, `${id}.png`), "legacy attachment");

  const resolved = await store.resolveAttachment("t1", id);

  assert.equal(await fs.readFile(resolved, "utf8"), "legacy attachment");
});

test("resolveAttachment reads files stored under the doubled `<id>.<ext>` name", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const id = "t1-3f2504e0-4f89-41d3-9a0c-0305e82c3301-txt";
  const directory = attachmentsDirOf(rootDir, "t1");
  await fs.mkdir(directory, { recursive: true });
  await fs.writeFile(path.join(directory, `${id}.txt`), "legacy attachment");

  const resolved = await store.resolveAttachment("t1", id);

  assert.equal(await fs.readFile(resolved, "utf8"), "legacy attachment");
});

test("an attachment id belonging to another thread is refused, not looked up", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const source = await writeSource(path.join(rootDir, "src"), "a.bin", 8);
  const ref = await store.putAttachment({ threadId: "t1", name: "a.bin", sourcePath: source });
  // The file arm names its absolute path too.
  assert.equal(ref.type, "file");
  assert.equal(ref.path, await store.resolveAttachment("t1", ref.id));

  await assert.rejects(store.resolveAttachment("t2", ref.id), /does not belong/);
  await assert.rejects(
    store.resolveAttachment("t1", "../../../etc/passwd"),
    /does not belong/,
    "a traversal-shaped id never parses"
  );
  await assert.rejects(store.resolveAttachment("t1", "t1-00000000-0000-4000-8000-000000009999-bin"), /not found/);
});

test("an image MIME type applies the image size cap even to a binary filename", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const big = await writeSource(path.join(rootDir, "src"), "image.bin", 11 * 1024 * 1024);
  await assert.rejects(
    store.putAttachment({ threadId: "t1", name: "image.bin", mimeType: "image/png", sourcePath: big }),
    /over the/
  );
  // The same bytes with a non-image MIME type are under the 50 MiB file limit.
  const ref = await store.putAttachment({
    threadId: "t1",
    name: "big.bin",
    mimeType: "application/octet-stream",
    sourcePath: big
  });
  assert.equal(ref.type, "file");
});

test("pruneAttachments keeps referenced files and sweeps stale orphans", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const src = path.join(rootDir, "src");
  const keptRef = await store.putAttachment({
    threadId: "t1",
    name: "kept.bin",
    sourcePath: await writeSource(src, "kept.bin", 8)
  });
  const orphanRef = await store.putAttachment({
    threadId: "t1",
    name: "orphan.bin",
    sourcePath: await writeSource(src, "orphan.bin", 8)
  });
  await store.append({ threadId: "t1", events: [created(), message("t1", "m1", [keptRef])] });
  await store.drain();

  // Right now nothing is swept: an unreferenced upload inside the grace window
  // is a turn that has not dispatched yet.
  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(1) });
  await store.resolveAttachment("t1", orphanRef.id);

  // Two days later it is an orphan.
  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(48) });
  await store.resolveAttachment("t1", keptRef.id);
  await assert.rejects(store.resolveAttachment("t1", orphanRef.id), /not found/);
});

test("a published page stays while any log line names it, past the fold's window", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const src = path.join(rootDir, "src");
  const page = await store.putAttachment({
    threadId: "t1",
    name: "page.html",
    mimeType: "text/html",
    sourcePath: await writeSource(src, "page.html", 64)
  });
  const orphanPage = await store.putAttachment({
    threadId: "t1",
    name: "page.html",
    mimeType: "text/html",
    sourcePath: await writeSource(src, "page2.html", 64)
  });
  assert.match(page.id, /-html$/);
  // Claude's shape, as the host's ingestion persists it (the session-tool
  // marker stamped): the reference is JSON text inside the tool_result block.
  const result = JSON.stringify({ htmlRender: { attachmentId: page.id, title: "Chart", height: 300 }, message: "Shown." });
  await store.append({
    threadId: "t1",
    events: [
      created(),
      activityEvent("render", {
        itemType: "mcp_tool_call",
        status: "completed",
        data: {
          toolName: "mcp__orquester__html_render",
          sessionTool: { name: "html_render" },
          result: { type: "tool_result", content: [{ type: "text", text: result }] }
        }
      })
    ]
  });
  await store.drain();

  // While the fold holds the row, the fold's own scan keeps the page.
  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(48) });
  await store.resolveAttachment("t1", page.id);
  await assert.rejects(store.resolveAttachment("t1", orphanPage.id), /not found/, "an unnamed page is an orphan");

  // Push the row well past the 500-row window the fold keeps.
  await store.append({ threadId: "t1", events: Array.from({ length: 600 }, (_, i) => activityEvent(`noise-${i}`, { i })) });
  await store.drain();
  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(96) });
  await assert.doesNotReject(store.resolveAttachment("t1", page.id), "the old log reference still serves its page");

  // A log read that fails partway (EIO) never reads as "nothing names it":
  // the sweep skips the thread instead of deleting the page.
  const realCreateReadStream = fsSync.createReadStream;
  const failing = ((file: fsSync.PathLike, options?: unknown) => {
    if (String(file).endsWith("events.ndjson")) {
      return new Readable({
        read() {
          this.destroy(Object.assign(new Error("EIO: i/o error, read"), { code: "EIO" }));
        }
      });
    }
    return realCreateReadStream(file, options as Parameters<typeof realCreateReadStream>[1]);
  }) as typeof fsSync.createReadStream;
  (fsSync as { createReadStream: typeof fsSync.createReadStream }).createReadStream = failing;
  syncBuiltinESMExports();
  try {
    await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(144) });
  } finally {
    (fsSync as { createReadStream: typeof fsSync.createReadStream }).createReadStream = realCreateReadStream;
    syncBuiltinESMExports();
  }
  await store.resolveAttachment("t1", page.id);
});

test("an inline image row's picture stays while its row is held or named in the log", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const src = path.join(rootDir, "src");
  const image = await store.putAttachment({
    threadId: "t1",
    name: "codex-image.png",
    mimeType: "image/png",
    sourcePath: await writeSource(src, "a.png", 64)
  });
  const orphan = await store.putAttachment({
    threadId: "t1",
    name: "codex-image.png",
    mimeType: "image/png",
    sourcePath: await writeSource(src, "b.png", 64)
  });
  // A Codex `image_generation` row, as its adapter writes it.
  await store.append({
    threadId: "t1",
    events: [
      created(),
      activityEvent("image", {
        itemType: "image_generation",
        status: "completed",
        data: { imageRef: { images: [{ attachmentId: image.id, mimeType: "image/png", caption: "a fox" }] } }
      })
    ]
  });
  await store.drain();

  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(48) });
  await store.resolveAttachment("t1", image.id);
  await assert.rejects(store.resolveAttachment("t1", orphan.id), /not found/, "an unnamed image is an orphan");

  // Past the 500-row window the fold keeps, the log's reference still holds it.
  await store.append({ threadId: "t1", events: Array.from({ length: 600 }, (_, i) => activityEvent(`noise-${i}`, { i })) });
  await store.drain();
  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(96) });
  await assert.doesNotReject(store.resolveAttachment("t1", image.id));
});

test("an image an image row shows stays past the fold's window; an image never shown goes", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const src = path.join(rootDir, "src");
  const put = async (name: string) =>
    store.putAttachment({ threadId: "t1", name, mimeType: "image/png", sourcePath: await writeSource(src, name, 64) });
  const shown = await put("shot.png");
  const unsent = await put("unsent.png");
  const result = JSON.stringify({ imageRef: { images: [{ attachmentId: shown.id, mimeType: "image/png" }] }, shown: 1 });
  await store.append({
    threadId: "t1",
    events: [
      created(),
      activityEvent("show", {
        itemType: "mcp_tool_call",
        status: "completed",
        data: {
          toolName: "mcp__orquester__show_image",
          sessionTool: { name: "show_image" },
          result: { type: "tool_result", content: [{ type: "text", text: result }] }
        }
      })
    ]
  });
  await store.drain();

  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(48) });
  await store.resolveAttachment("t1", shown.id);
  await assert.rejects(store.resolveAttachment("t1", unsent.id), /not found/, "an image nothing names is an orphan");

  await store.append({ threadId: "t1", events: Array.from({ length: 600 }, (_, i) => activityEvent(`noise-${i}`, { i })) });
  await store.drain();
  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(96) });
  await assert.doesNotReject(store.resolveAttachment("t1", shown.id), "the old image row still serves its image");
});

test("pruneAttachments sweeps .part files after an hour and pending uploads after a day", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  await store.drain();

  const attachments = attachmentsDirOf(rootDir, "t1");
  await fs.mkdir(attachments, { recursive: true });
  const partial = path.join(attachments, "upload.part");
  await fs.writeFile(partial, "x");

  const pending = store.pendingAttachmentsDir();
  await fs.mkdir(pending, { recursive: true });
  const pendingFile = path.join(pending, "pending-00000000-0000-4000-8000-000000000001-bin.bin");
  await fs.writeFile(pendingFile, "x");

  await store.pruneAttachments({ now: hoursFromNow(0.5) });
  await fs.stat(partial);
  await fs.stat(pendingFile);

  await store.pruneAttachments({ now: hoursFromNow(2) });
  await assert.rejects(fs.stat(partial), "a .part is stale after an hour");
  await fs.stat(pendingFile);

  await store.pruneAttachments({ now: hoursFromNow(48) });
  await assert.rejects(fs.stat(pendingFile), "a pending upload is stale after a day");
});

test("readItem serves the FULL payload, even for a row past the fold's window", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const bigOutput = "y".repeat(40_000);
  const stored = { itemType: "command_execution", data: { rawOutput: { stdout: bigOutput } } };

  await store.append({ threadId: "t1", events: [created(), activityEvent("a-old", stored)] });
  // Push it well past the 500-row retention window the fold keeps.
  await store.append({ threadId: "t1", events: Array.from({ length: 600 }, (_, i) => activityEvent(`noise-${i}`, { i })) });
  await store.drain();

  const item = await store.readItem("t1", "a-old");
  assert.ok(item && item.kind === "activity");
  const payload = item.payload as { data: { rawOutput: { stdout: string } } };
  assert.equal(payload.data.rawOutput.stdout, bigOutput);
  assert.equal(await store.readItem("t1", "never-written"), null);
});

// --- regressions ---------------------------------------------------

test("an unusable thread id is refused before it reaches path.join or rm -rf", async (t) => {
  // the host is a separate process with its own trust boundary; one
  // wrong caller would turn a DELETE into an arbitrary recursive delete.
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  for (const bad of ["../../etc", "a/b", "", ".hidden", "..", "x".repeat(200)]) {
    await assert.rejects(store.deleteThread(bad), /unusable thread id/, bad);
    await assert.rejects(store.loadHead(bad), /unusable thread id/, bad);
  }
});

test("the image cap follows the stored extension, not just the declared mime", async (t) => {
  // `?name=x.png&type=application/octet-stream` carried 40 MiB in under
  // the 50 MiB FILE limit and was then re-declared `image/png` on the turn.
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  const big = await writeSource(path.join(rootDir, "src"), "sneaky.png", 11 * 1024 * 1024);
  await assert.rejects(
    store.putAttachment({
      threadId: "t1",
      name: "sneaky.png",
      mimeType: "application/octet-stream",
      sourcePath: big
    }),
    /over the/
  );
});

test("the host-wide sweep removes stale raw-log files", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, clock: fixedClock(), idGen: countingIds() });
  t.after(() => store.close());
  await store.append({ threadId: "t1", events: [created()] });
  await store.drain();
  // A stale rotated rung from a thread with no open writer.
  const rung = path.join(rootDir, "threads", "t1", "raw.ndjson.1");
  await fs.writeFile(rung, "old\n");
  const ancient = (Date.now() - 30 * 24 * 60 * 60 * 1000) / 1000;
  await fs.utimes(rung, ancient, ancient);

  await store.pruneAttachments({ now: hoursFromNow(0) });
  await assert.rejects(fs.stat(rung), "the sweep must reach raw logs, not just attachments");
});

test("the startup sweep avoids history folds and leaves completed attachments for the deep sweep", async (t) => {
  const rootDir = await tempRoot();
  const store = createThreadStore({ rootDir, idGen: countingIds() });
  t.after(() => store.close());
  const src = path.join(rootDir, "src");
  const orphan = await store.putAttachment({
    threadId: "t1",
    name: "orphan.bin",
    sourcePath: await writeSource(src, "orphan.bin", 8)
  });
  await store.append({ threadId: "t1", events: [created()] });
  await store.drain();

  const partial = path.join(attachmentsDirOf(rootDir, "t1"), "upload.part");
  await fs.writeFile(partial, "partial");
  const ancient = (Date.now() - 30 * 24 * 60 * 60 * 1000) / 1000;
  await fs.utimes(partial, ancient, ancient);
  const rung = path.join(threadDir(rootDir, "t1"), "raw.ndjson.1");
  await fs.writeFile(rung, "old\n");
  await fs.utimes(rung, ancient, ancient);

  await store.sweepStartup();

  await store.resolveAttachment("t1", orphan.id);
  await assert.rejects(fs.stat(partial), "the cheap pass still removes stale partial uploads");
  await assert.rejects(fs.stat(rung), "the cheap pass still enforces the raw-log ceiling");

  await store.pruneAttachments({ threadId: "t1", now: hoursFromNow(48) });
  await assert.rejects(
    store.resolveAttachment("t1", orphan.id),
    "the scheduled deep pass still collects completed orphans"
  );
  store.close();
});
