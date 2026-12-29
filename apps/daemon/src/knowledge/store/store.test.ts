import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import { parse as parseYaml } from "yaml";
import { KNOWLEDGE_ENTRY_MAX_BYTES, KNOWLEDGE_SAVE_MAX_ENTRIES, KNOWLEDGE_TITLE_MAX } from "@orquester/api";
import { knowledgeCollectionsPath, knowledgeEntriesDir, knowledgeMykgInputDir } from "@orquester/config";
import type { KnowledgeEntryChange } from "../ports.ts";
import { parseEntryFile } from "./entry-file.ts";
import { KnowledgeError } from "./errors.ts";
import { normalizeKnowledgeUrl } from "./normalize.ts";
import { KnowledgeStore } from "./store.ts";

async function setup(t: TestContext) {
  const appdir = await mkdtemp(join(tmpdir(), "kg-store-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const warnings: string[] = [];
  const logger = { warn: (m: string) => warnings.push(m), error: (m: string) => warnings.push(m) };
  const open = async () => {
    const store = await KnowledgeStore.open({ appdir, logger });
    const changes: KnowledgeEntryChange[] = [];
    store.onChange((c) => changes.push(c));
    return { store, changes };
  };
  return { appdir, open, warnings };
}

async function rejects(promise: Promise<unknown>, code: string, pattern?: RegExp): Promise<void> {
  await assert.rejects(promise, (error: unknown) => {
    assert.ok(error instanceof KnowledgeError, String(error));
    assert.equal(error.code, code);
    if (pattern) assert.match(error.message, pattern);
    return true;
  });
}

const POST = "Alternatives pages convert well.\n\nWrite one per competitor: [competitor] vs [you], honest tables.";

test("save writes the entry, the frontmatter round-trips, and the mirror carries the header", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  const outcome = await store.save({
    entries: [
      {
        body: POST,
        title: "Competitor page strategy",
        kind: "thread",
        author: "Om Patel",
        handle: "@om_patel5",
        postedAt: "2026-10-11",
        url: "https://twitter.com/om_patel5/status/123?s=20",
        collections: ["SEO"]
      }
    ],
    newCollections: [{ name: "SEO", description: "Search engines" }],
    sessionId: "sess-1"
  });
  assert.equal(outcome.createdCollections.length, 1);
  const seo = outcome.createdCollections[0]!;
  assert.match(seo.id, /^kc_[a-z2-7]{10}$/);
  assert.equal(seo.color, "chart-1");
  const [result] = outcome.results;
  assert.equal(result!.status, "saved");
  assert.match(result!.entryId, /^ke_[a-z2-7]{12}$/);
  assert.deepEqual(result!.collections, [seo.id]);
  assert.equal(result!.citation, `[Competitor page strategy · @om_patel5](orquester-knowledge:entry/${result!.entryId})`);
  assert.deepEqual(changes, [{ kind: "added", entryIds: [result!.entryId] }]);

  const meta = store.getMeta(result!.entryId)!;
  assert.equal(meta.handle, "om_patel5");
  assert.equal(meta.linkState, "pending");
  assert.deepEqual(meta.savedFrom, { by: "agent", sessionId: "sess-1" });
  const entry = await store.getEntry(result!.entryId);
  assert.equal(entry!.body, POST);

  const file = await readFile(join(knowledgeEntriesDir(appdir), `${result!.entryId}.md`), "utf8");
  assert.ok(file.startsWith("---\n"));
  assert.equal(parseEntryFile(file, result!.entryId).body, POST);

  const mirror = await readFile(join(knowledgeMykgInputDir(appdir), `${result!.entryId}.md`), "utf8");
  for (const metadata of ["Om Patel", "@om_patel5", "thread", "2026-10-11", "Competitor page strategy"]) assert.ok(mirror.includes(metadata), metadata);
  assert.ok(mirror.includes(POST), "the body reaches myKG verbatim");
  assert.ok(!mirror.includes(seo.id) && !mirror.includes("SEO"));

  // Reopen: the same entries and collections load from disk.
  const again = await open();
  assert.deepEqual(again.store.getMeta(result!.entryId), meta);
  assert.deepEqual(again.store.listCollections(), store.listCollections());
});

test("the mirror keeps a handle when the author and other metadata are absent", async (t) => {
  const { appdir, open } = await setup(t);
  const { store } = await open();
  await store.createCollection({ name: "Notes" });
  const { results } = await store.save({ entries: [{ body: "Another one entirely.", handle: "abc", collections: ["Notes"] }] });
  const mirror = await readFile(join(knowledgeMykgInputDir(appdir), `${results[0]!.entryId}.md`), "utf8");
  assert.ok(mirror.includes("@abc"));
});

test("unknown collections are refused with the valid names, and nothing is written", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  await store.createCollection({ name: "SEO" });
  await store.createCollection({ name: "Ads" });
  await rejects(
    store.save({
      entries: [
        { body: "first fine item", collections: ["SEO"] },
        { body: "second item", collections: ["Marketing"] }
      ],
      newCollections: [{ name: "SaaS", description: "Running SaaS" }]
    }),
    "KNOWLEDGE_UNKNOWN_COLLECTION",
    /"SEO", "Ads", "SaaS"/
  );
  assert.equal(store.listMeta().length, 0);
  assert.equal(store.listCollections().length, 2);
  assert.deepEqual(await readdir(knowledgeEntriesDir(appdir)), []);
  assert.deepEqual(changes, []);
});

test("a title derived from a long first line never ends in half an emoji", async (t) => {
  const { open } = await setup(t);
  const { store } = await open();
  // The emoji's first half is the last unit that fits before the "…".
  const line = `${"a".repeat(78)}😀 and more`;
  await store.save({ entries: [{ body: line, collections: ["SEO"] }], newCollections: [{ name: "SEO", description: "Search" }] });
  assert.equal(store.listMeta()[0]!.title, `${"a".repeat(78)}…`);
});

test("limits use the contract's codes", async (t) => {
  const { open } = await setup(t);
  const { store } = await open();
  await store.createCollection({ name: "SEO" });
  await rejects(store.save({ entries: [] }), "KNOWLEDGE_INVALID");
  await rejects(
    store.save({ entries: Array.from({ length: KNOWLEDGE_SAVE_MAX_ENTRIES + 1 }, (_, i) => ({ body: `b${i}`, collections: ["SEO"] })) }),
    "KNOWLEDGE_TOO_LARGE"
  );
  await rejects(store.save({ entries: [{ body: "x".repeat(KNOWLEDGE_ENTRY_MAX_BYTES + 1), collections: ["SEO"] }] }), "KNOWLEDGE_TOO_LARGE");
  await rejects(store.save({ entries: [{ body: "   ", collections: ["SEO"] }] }), "KNOWLEDGE_INVALID");
  await rejects(store.save({ entries: [{ body: "ok", collections: [] }] }), "KNOWLEDGE_INVALID");
  await rejects(store.save({ entries: [{ body: "ok", title: "t".repeat(201), collections: ["SEO"] }] }), "KNOWLEDGE_INVALID");
  await rejects(store.save({ entries: [{ body: "ok", url: "ftp://x", collections: ["SEO"] }] }), "KNOWLEDGE_INVALID");
  await rejects(store.save({ entries: [{ body: "ok", postedAt: "last week", collections: ["SEO"] }] }), "KNOWLEDGE_INVALID");
  await rejects(
    store.save({ entries: [{ body: "ok", collections: ["New"] }], newCollections: [{ name: "New", description: "" }] }),
    "KNOWLEDGE_INVALID"
  );
  await rejects(store.createCollection({ name: "seo" }), "KNOWLEDGE_COLLECTION_EXISTS");
  await rejects(store.createCollection({ name: "x".repeat(61) }), "KNOWLEDGE_INVALID");
  await rejects(store.updateCollection("kc_aaaaaaaaaa", { name: "y" }), "KNOWLEDGE_NOT_FOUND");
});

test("dedup: same URL, same normalized text, near-identical text; new collections are unioned in", async (t) => {
  const { open } = await setup(t);
  const { store, changes } = await open();
  const seo = await store.createCollection({ name: "SEO" });
  const ads = await store.createCollection({ name: "Ads" });
  const saas = await store.createCollection({ name: "SaaS" });
  const long = Array.from({ length: 60 }, (_, i) => `word${i}`).join(" ");
  const first = await store.save({
    entries: [
      { body: POST, url: "https://www.x.com/om/status/42/?utm_source=a", collections: ["SEO"] },
      { body: long, collections: [seo.id] }
    ]
  });
  const [a, b] = first.results.map((r) => r.entryId);
  changes.length = 0;

  const second = await store.save({
    entries: [
      { body: "Entirely different text", url: "http://twitter.com/someone/status/42?s=20&t=abc", collections: ["Ads"] },
      { body: `  ${POST.replace(/\n\n/, "\n   \n")}  `, collections: ["SEO"] },
      { body: long.replace("word59", "word59 extra"), collections: ["SaaS"] }
    ]
  });
  assert.deepEqual(
    second.results.map((r) => [r.status, r.entryId]),
    [
      ["duplicate", a],
      ["duplicate", a],
      ["duplicate", b]
    ]
  );
  assert.deepEqual(store.getMeta(a!)!.collections, [seo.id, ads.id]);
  assert.deepEqual(store.getMeta(b!)!.collections, [seo.id, saas.id]);
  assert.deepEqual(second.results[0]!.collections, [seo.id, ads.id]);
  assert.deepEqual(changes, [{ kind: "relabelled", entryIds: [a, b] }]);
  assert.equal(store.listMeta().length, 2);

  // Inside one request: the later copy is a duplicate of the earlier new entry.
  changes.length = 0;
  const third = await store.save({
    entries: [
      { body: "A fresh idea about pricing pages", collections: ["SaaS"] },
      { body: "A fresh idea about pricing pages", collections: ["Ads"] }
    ]
  });
  assert.equal(third.results[0]!.status, "saved");
  assert.equal(third.results[1]!.status, "duplicate");
  assert.equal(third.results[1]!.entryId, third.results[0]!.entryId);
  assert.deepEqual(store.getMeta(third.results[0]!.entryId)!.collections, [saas.id, ads.id]);
  assert.deepEqual(changes, [{ kind: "added", entryIds: [third.results[0]!.entryId] }]);

  // Not near-identical: a substantially different text is a new entry.
  const fourth = await store.save({ entries: [{ body: `${long} ${long.split(" ").reverse().join(" ")}`, collections: ["SEO"] }] });
  assert.equal(fourth.results[0]!.status, "saved");
});

test("linkContext: absent reads null; recorded in the frontmatter, it survives relabels and a reopen; no change event", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  const { results } = await store.save({ entries: [{ body: POST, title: "Alt pages", collections: ["SEO"] }], newCollections: [{ name: "SEO", description: "Search" }] });
  const id = results[0]!.entryId;
  assert.equal(store.linkContext(id), null, "an entry linked before neighbour context has none");
  assert.equal(store.linkContext("ke_000000000000"), null);
  changes.length = 0;
  await store.setLinkContext([id, "ke_000000000000"], 1);
  assert.equal(store.linkContext(id), 1);
  assert.deepEqual(changes, [], "nothing to re-link or re-index");
  const path = join(knowledgeEntriesDir(appdir), `${id}.md`);
  assert.match(await readFile(path, "utf8"), /\nlinkContext: 1\n/);
  await store.updateEntry(id, { url: "https://example.com/alt" });
  await store.setLinkState([id], "linked");
  assert.equal(store.linkContext(id), 1, "a rewrite that links nothing again carries it");
  const reopened = (await open()).store;
  assert.equal(reopened.linkContext(id), 1);
  // A value this build cannot read (a hand edit) reads as none; the file still loads.
  await writeFile(path, (await readFile(path, "utf8")).replace("linkContext: 1", "linkContext: soon"));
  const third = (await open()).store;
  assert.equal(third.getMeta(id)?.url, "https://example.com/alt");
  assert.equal(third.linkContext(id), null);
});

test("linkContext: an edit drops it (the entry is linked again, and that run records its own)", async (t) => {
  const { appdir, open } = await setup(t);
  const { store } = await open();
  const { results } = await store.save({
    entries: [
      { body: POST, title: "Alt pages", collections: ["SEO"] },
      { body: "Annual billing lifts cash flow.", title: "Billing", collections: ["SEO"] },
      { body: "A third note.", title: "Third", collections: ["SEO"] }
    ],
    newCollections: [{ name: "SEO", description: "Search" }]
  });
  const [body, title, merged] = results.map((r) => r.entryId!);
  await store.setLinkContext([body!, title!, merged!], 1);
  await store.updateEntry(body!, { body: `${POST}\n\nOne more line.` });
  assert.equal(store.linkContext(body!), null, "a body edit");
  assert.doesNotMatch(await readFile(join(knowledgeEntriesDir(appdir), `${body}.md`), "utf8"), /linkContext/);
  await store.updateEntry(title!, { title: "Annual billing" });
  assert.equal(store.linkContext(title!), null, "a title edit (it reaches the mirror)");
  await store.mergeEntries({ ids: [merged!, title!], keep: merged!, body: "A third note, merged." });
  assert.equal(store.linkContext(merged!), null, "a merge that changed the kept entry's text");
  assert.equal((await open()).store.linkContext(body!), null, "and so after a reopen");
});

test("url normalization", () => {
  assert.equal(normalizeKnowledgeUrl("https://twitter.com/a/status/1?s=20"), "https://x.com/i/status/1");
  assert.equal(normalizeKnowledgeUrl("http://www.Example.com/Path/?utm_medium=x&b=2&a=1#frag"), "https://example.com/Path?a=1&b=2");
  assert.equal(normalizeKnowledgeUrl("https://example.com/"), "https://example.com");
  assert.equal(normalizeKnowledgeUrl("mailto:x@y"), null);
});

test("edits: text edits are `edited` and rewrite the mirror; collection-only edits are `relabelled` and leave it alone", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  const seo = await store.createCollection({ name: "SEO" });
  const ads = await store.createCollection({ name: "Ads" });
  const { results } = await store.save({ entries: [{ body: POST, title: "Alt pages", collections: ["SEO"] }] });
  const id = results[0]!.entryId;
  const hashBefore = store.getMeta(id)!.contentHash;
  await store.setLinkState([id], "linked");
  const mirrorPath = join(knowledgeMykgInputDir(appdir), `${id}.md`);
  const mirrorBefore = await readFile(mirrorPath, "utf8");
  changes.length = 0;

  await store.updateEntry(id, { collections: [seo.id, ads.id] });
  assert.deepEqual(changes, [{ kind: "relabelled", entryIds: [id] }]);
  assert.equal(await readFile(mirrorPath, "utf8"), mirrorBefore);
  assert.equal(store.getMeta(id)!.linkState, "linked");

  await store.updateEntry(id, { url: "https://example.com/a" });
  assert.equal(changes.at(-1)!.kind, "relabelled");

  // No-op edit: no event.
  await store.updateEntry(id, { title: "Alt pages" });
  assert.equal(changes.length, 2);

  await store.updateEntry(id, { body: `${POST}\n\nAnd one more line.` });
  assert.deepEqual(changes.at(-1), { kind: "edited", entryIds: [id] });
  assert.equal(store.getMeta(id)!.linkState, "pending");
  assert.notEqual(store.getMeta(id)!.contentHash, hashBefore);
  assert.ok((await readFile(mirrorPath, "utf8")).includes("And one more line."));

  await store.updateEntry(id, { author: "Om" });
  assert.equal(changes.at(-1)!.kind, "edited");
  assert.ok((await readFile(mirrorPath, "utf8")).includes("Om"));

  await rejects(store.updateEntry(id, { collections: ["kc_zzzzzzzzzz"] }), "KNOWLEDGE_UNKNOWN_COLLECTION");
  await rejects(store.updateEntry("ke_aaaaaaaaaaaa", { title: "x" }), "KNOWLEDGE_NOT_FOUND");
});

test("an edit whose mirror file cannot be written changes nothing, and the same edit sent again is taken", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  await store.createCollection({ name: "SEO" });
  const { results } = await store.save({ entries: [{ body: POST, collections: ["SEO"] }, { body: "Something else entirely.", collections: ["SEO"] }] });
  const [id, other] = results.map((r) => r.entryId) as [string, string];
  const [entryPath, mirrorPath] = [join(knowledgeEntriesDir(appdir), `${id}.md`), join(knowledgeMykgInputDir(appdir), `${id}.md`)];
  const before = { file: await readFile(entryPath, "utf8"), mirror: await readFile(mirrorPath, "utf8"), entry: await store.getEntry(id) };
  changes.length = 0;

  // A directory stands in for any I/O error.
  await rm(mirrorPath);
  await mkdir(mirrorPath);
  await assert.rejects(store.updateEntry(id, { body: "New text." }));
  await assert.rejects(store.mergeEntries({ ids: [id, other], keep: id, body: "New text." }));
  assert.equal(await readFile(entryPath, "utf8"), before.file);
  assert.deepEqual(await store.getEntry(id), before.entry);
  assert.ok(store.getMeta(other), "a merge deleted nothing");
  assert.deepEqual(changes, []);

  await rm(mirrorPath, { recursive: true });
  await store.updateEntry(id, { body: "New text." });
  assert.deepEqual(changes, [{ kind: "edited", entryIds: [id] }]);
  assert.ok((await readFile(mirrorPath, "utf8")).includes("New text."));
});

test("a delete whose mirror file cannot be removed keeps the entry, and the same delete sent again is taken", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  await store.createCollection({ name: "SEO" });
  const { results } = await store.save({ entries: [{ body: POST, collections: ["SEO"] }, { body: "Something else entirely.", collections: ["SEO"] }] });
  const [id, other] = results.map((r) => r.entryId) as [string, string];
  const mirrorPath = join(knowledgeMykgInputDir(appdir), `${id}.md`);
  const before = await store.getEntry(id);
  changes.length = 0;

  // A directory stands in for any I/O error.
  await rm(mirrorPath);
  await mkdir(mirrorPath);
  await assert.rejects(store.deleteEntry(id));
  const merged = await store.mergeEntries({ ids: [id, other], keep: other });
  assert.deepEqual(merged.notDeleted, [{ id, message: "It could not be deleted." }]);
  assert.deepEqual(await store.getEntry(id), before);
  assert.deepEqual(changes, []);

  await rm(mirrorPath, { recursive: true });
  await store.deleteEntry(id);
  assert.equal(await store.getEntry(id), null);
  assert.deepEqual(changes, [{ kind: "deleted", entryIds: [id] }]);
});

test("deleting a collection relabels its entries; deleting an entry removes its mirror", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  const seo = await store.createCollection({ name: "SEO" });
  await store.createCollection({ name: "Ads" });
  const { results } = await store.save({
    entries: [
      { body: "one about seo", collections: ["SEO", "Ads"] },
      { body: "two about ads", collections: ["Ads"] }
    ]
  });
  changes.length = 0;
  await store.deleteCollection(seo.id);
  assert.deepEqual(changes, [{ kind: "relabelled", entryIds: [results[0]!.entryId] }]);
  assert.equal(store.listCollections().length, 1);
  assert.equal(store.getMeta(results[0]!.entryId)!.collections.length, 1);
  const collectionsFile = JSON.parse(await readFile(knowledgeCollectionsPath(appdir), "utf8")) as { collections: unknown[] };
  assert.equal(collectionsFile.collections.length, 1);

  const id = results[1]!.entryId;
  await store.deleteEntry(id);
  assert.deepEqual(changes.at(-1), { kind: "deleted", entryIds: [id] });
  assert.equal(store.getMeta(id), null);
  assert.ok(!(await readdir(knowledgeMykgInputDir(appdir))).includes(`${id}.md`));
  assert.ok(!(await readdir(knowledgeEntriesDir(appdir))).includes(`${id}.md`));
});

test("startup: malformed entries are skipped and kept; unknown fields survive; the mirror is reconciled", async (t) => {
  const { appdir, open, warnings } = await setup(t);
  const first = await open();
  await first.store.createCollection({ name: "SEO" });
  const { results } = await first.store.save({
    entries: [
      { body: "keep me", collections: ["SEO"] },
      { body: "stale mirror", title: "Saved title", collections: ["SEO"] }
    ]
  });
  const [keep, stale] = results.map((r) => r.entryId) as [string, string];
  const entries = knowledgeEntriesDir(appdir);
  const mirror = knowledgeMykgInputDir(appdir);

  // A newer build's field, a malformed file, a stale and a missing mirror, an orphan, a temp file.
  const keepPath = join(entries, `${keep}.md`);
  await writeFile(keepPath, (await readFile(keepPath, "utf8")).replace("---\n", "---\nfutureField:\n  nested: 1\n"));
  const brokenId = "ke_brokenbroken";
  const brokenText = "---\nid: [unclosed\n---\nbody";
  await writeFile(join(entries, `${brokenId}.md`), brokenText);
  await writeFile(join(mirror, `${brokenId}.md`), "old mirror of the broken one");
  await writeFile(join(mirror, `${stale}.md`), "stale");
  await rm(join(mirror, `${keep}.md`));
  await writeFile(join(mirror, "ke_orphanorphan.md"), "orphan");
  await writeFile(join(mirror, "notes.md"), "stray");
  await writeFile(join(entries, `.${keep}.md.abc.tmp`), "partial");

  const { store } = await open();
  assert.deepEqual(store.listMeta().map((m) => m.id).sort(), [keep, stale].sort());
  assert.ok(warnings.some((w) => w.includes(brokenId)));
  assert.equal(await readFile(join(entries, `${brokenId}.md`), "utf8"), brokenText);
  assert.deepEqual((await readdir(mirror)).sort(), [`${brokenId}.md`, `${keep}.md`, `${stale}.md`].sort());
  assert.ok((await readFile(join(mirror, `${stale}.md`), "utf8")).includes("stale mirror"));
  assert.ok(!(await readdir(entries)).some((n) => n.endsWith(".tmp")));

  // A rewrite (relabel) keeps the unknown field.
  const ads = await store.createCollection({ name: "Ads" });
  await store.updateEntry(keep, { collections: [ads.id] });
  const rewritten = await readFile(keepPath, "utf8");
  assert.match(rewritten, /futureField:\n {2}nested: 1/);
});

test("a corrupt collections.json is moved aside, not overwritten", async (t) => {
  const { appdir, open, warnings } = await setup(t);
  await open();
  await writeFile(knowledgeCollectionsPath(appdir), "{not json");
  const { store } = await open();
  assert.deepEqual(store.listCollections(), []);
  assert.ok(warnings.some((w) => w.includes("moved")));
  const names = await readdir(join(appdir, "daemon", "plugins", "knowledge-graph"));
  assert.ok(names.some((n) => n.startsWith("collections.json.corrupt-")));
});

test("collection colours go round-robin and writes are serialized", async (t) => {
  const { open } = await setup(t);
  const { store } = await open();
  const made = await Promise.all(Array.from({ length: 8 }, (_, i) => store.createCollection({ name: `C${i}` })));
  assert.deepEqual(
    made.map((c) => c.color),
    ["chart-1", "chart-2", "chart-3", "chart-4", "chart-5", "chart-6", "chart-1", "chart-2"]
  );
  const saves = await Promise.all(
    Array.from({ length: 10 }, (_, i) => store.save({ entries: [{ body: `entry number ${i} with its own words`, collections: ["C0"] }] }))
  );
  assert.equal(new Set(saves.map((s) => s.results[0]!.entryId)).size, 10);
  assert.equal(store.listMeta().length, 10);
});

test("a save is all or nothing even when relabelling a duplicate fails after the new entries were written", async (t) => {
  const { appdir, open } = await setup(t);
  const { store, changes } = await open();
  await store.createCollection({ name: "SEO" });
  await store.createCollection({ name: "Ads" });
  const first = await store.save({ entries: [{ body: POST, url: "https://x.com/om/status/42", collections: ["SEO"] }] });
  const existing = first.results[0]!.entryId;
  changes.length = 0;
  // The existing entry's file can no longer be rewritten (a directory stands in for any I/O error).
  const path = join(knowledgeEntriesDir(appdir), `${existing}.md`);
  await rm(path);
  await mkdir(path);
  await assert.rejects(
    store.save({
      entries: [
        { body: "A brand new note about ad budgets.", collections: ["Ads"] },
        { body: "Different words", url: "https://twitter.com/om/status/42?s=20", collections: ["Ads"] }
      ]
    })
  );
  assert.equal(store.listMeta().length, 1, "the new entry was not kept");
  assert.deepEqual(changes, []);
  const files = (await readdir(knowledgeEntriesDir(appdir))).filter((n) => n.endsWith(".md"));
  assert.deepEqual(files, [`${existing}.md`]);
  assert.deepEqual((await readdir(knowledgeMykgInputDir(appdir))).filter((n) => n.endsWith(".md")), [`${existing}.md`]);
});

test("bodies without a single word are only duplicates when identical", async (t) => {
  const { open } = await setup(t);
  const { store } = await open();
  await store.createCollection({ name: "SEO" });
  const outcome = await store.save({
    entries: [
      { body: "🔥🔥🔥", collections: ["SEO"] },
      { body: "→ ✅ ✅", collections: ["SEO"] }
    ]
  });
  assert.deepEqual(outcome.results.map((r) => r.status), ["saved", "saved"]);
  const again = await store.save({ entries: [{ body: "👀", collections: ["SEO"] }, { body: "🔥🔥🔥", collections: ["SEO"] }] });
  assert.deepEqual(again.results.map((r) => r.status), ["saved", "duplicate"]);
  assert.equal(again.results[1]!.entryId, outcome.results[0]!.entryId);
});

test("a collections.json from a newer version is left in place and never written over", async (t) => {
  const { appdir, open, warnings } = await setup(t);
  await open();
  const newer = `${JSON.stringify({ version: 2, collections: [{ key: "seo", label: "SEO" }] }, null, 2)}\n`;
  await writeFile(knowledgeCollectionsPath(appdir), newer);
  const { store } = await open();
  assert.deepEqual(store.listCollections(), []);
  assert.ok(warnings.some((w) => w.includes("newer")));
  await assert.rejects(store.createCollection({ name: "Ads" }), (error: unknown) => error instanceof KnowledgeError && /newer/.test(error.message));
  await assert.rejects(
    store.save({ entries: [{ body: "A note", collections: ["Ads"] }], newCollections: [{ name: "Ads", description: "Ads" }] }),
    (error: unknown) => error instanceof KnowledgeError && /newer/.test(error.message)
  );
  assert.equal(await readFile(knowledgeCollectionsPath(appdir), "utf8"), newer);
  const names = await readdir(join(appdir, "daemon", "plugins", "knowledge-graph"));
  assert.ok(!names.some((n) => n.includes("corrupt")));
  assert.equal(store.listMeta().length, 0);
});

test("a collection colour this build does not know shows as a palette colour and stays on disk through rewrites", async (t) => {
  const { appdir, open } = await setup(t);
  await open();
  const AT = "2026-10-23T09:00:00.000Z";
  const record = { id: "kc_abcdefghij", name: "SEO", description: "", color: "chart-9", createdAt: AT, updatedAt: AT };
  await writeFile(knowledgeCollectionsPath(appdir), JSON.stringify({ version: 1, collections: [record] }));
  const { store } = await open();
  assert.equal(store.getCollection(record.id)!.color, "chart-1");
  await store.updateCollection(record.id, { name: "Search" });
  await store.createCollection({ name: "Ads" });
  const onDisk = JSON.parse(await readFile(knowledgeCollectionsPath(appdir), "utf8")) as { collections: { id: string; name: string; color: string }[] };
  const kept = onDisk.collections.find((c) => c.id === record.id)!;
  assert.equal(kept.name, "Search");
  assert.equal(kept.color, "chart-9");
  // Recolouring it is an ordinary change.
  await store.updateCollection(record.id, { color: "chart-3" });
  const recoloured = JSON.parse(await readFile(knowledgeCollectionsPath(appdir), "utf8")) as typeof onDisk;
  assert.equal(recoloured.collections.find((c) => c.id === record.id)!.color, "chart-3");
});

test("savedFrom: unknown keys and an unknown `by` are read tolerantly and written back as found", async (t) => {
  const { appdir, open, warnings } = await setup(t);
  const first = await open();
  await first.store.createCollection({ name: "SEO" });
  const ads = await first.store.createCollection({ name: "Ads" });
  const { results } = await first.store.save({
    entries: [
      { body: "an agent saved this one", collections: ["SEO"] },
      { body: "a workflow saved this one", collections: ["SEO"] },
      { body: "something else saved this one", collections: ["SEO"] }
    ],
    sessionId: "sess-1"
  });
  const [extraKey, newerBy, newerByNoSession] = results.map((r) => r.entryId) as [string, string, string];
  const path = (id: string) => join(knowledgeEntriesDir(appdir), `${id}.md`);
  const swap = async (id: string, savedFrom: string) => {
    const text = await readFile(path(id), "utf8");
    await writeFile(path(id), text.replace(/savedFrom:\n(?: {2}.*\n)+/, `savedFrom:\n${savedFrom}`));
  };
  await swap(extraKey, "  by: agent\n  sessionId: sess-1\n  via: mcp\n");
  await swap(newerBy, "  by: workflow\n  sessionId: sess-1\n  runId: run-7\n");
  await swap(newerByNoSession, "  by: schedule\n");

  const { store } = await open();
  assert.deepEqual(store.listMeta().map((m) => m.id).sort(), [extraKey, newerBy, newerByNoSession].sort());
  assert.ok(!warnings.some((w) => w.includes("skipped")), warnings.join("\n"));
  assert.deepEqual(store.getMeta(extraKey)!.savedFrom, { by: "agent", sessionId: "sess-1" });
  assert.deepEqual(store.getMeta(newerBy)!.savedFrom, { by: "agent", sessionId: "sess-1" });
  assert.deepEqual(store.getMeta(newerByNoSession)!.savedFrom, { by: "user" });

  for (const id of [extraKey, newerBy, newerByNoSession]) await store.updateEntry(id, { collections: [ads.id] });
  const savedFromOf = async (id: string) => (parseYaml((await readFile(path(id), "utf8")).split("---\n")[1]!) as { savedFrom: unknown }).savedFrom;
  assert.deepEqual(await savedFromOf(extraKey), { by: "agent", sessionId: "sess-1", via: "mcp" });
  assert.deepEqual(await savedFromOf(newerBy), { by: "workflow", sessionId: "sess-1", runId: "run-7" });
  assert.deepEqual(await savedFromOf(newerByNoSession), { by: "schedule" });
});

// ---------------------------------------------------------------------------
// Merging
// ---------------------------------------------------------------------------

/** Three entries saved one after the other (oldest first), in SEO, Ads and Growth+SEO. */
async function threeToMerge(t: TestContext) {
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2026-10-23T10:00:00.000Z") });
  const env = await setup(t);
  const { store, changes } = await env.open();
  const seo = await store.createCollection({ name: "SEO" });
  const ads = await store.createCollection({ name: "Ads" });
  const growth = await store.createCollection({ name: "Growth" });
  const save = async (body: string, collections: string[]) => (await store.save({ entries: [{ body, title: body.slice(0, 20), collections }] })).results[0]!.entryId;
  const oldest = await save("Alternatives pages convert well for every competitor.", ["SEO"]);
  t.mock.timers.setTime(Date.parse("2026-10-23T10:00:01.000Z"));
  const middle = await save("Comparison tables beat feature lists on landing pages.", ["Ads"]);
  t.mock.timers.setTime(Date.parse("2026-10-23T10:00:02.000Z"));
  const newest = await save("Programmatic SEO needs one honest page per competitor.", ["Growth", "SEO"]);
  changes.length = 0;
  return { ...env, store, changes, seo, ads, growth, oldest, middle, newest };
}

test("merge: keeps the oldest by default, unions collections (its own first, then the others' in order), deletes the rest", async (t) => {
  const { appdir, store, changes, seo, ads, growth, oldest, middle, newest } = await threeToMerge(t);
  const before = store.getMeta(oldest)!;
  const outcome = await store.mergeEntries({ ids: [newest, middle, oldest] });
  assert.equal(outcome.kept.id, oldest);
  assert.deepEqual(outcome.kept.collections, [seo.id, growth.id, ads.id]);
  assert.deepEqual(outcome.deleted, [newest, middle]);
  assert.deepEqual(outcome.notDeleted, []);
  assert.equal(outcome.keptChanged, true);
  assert.equal(outcome.collectionsChanged, true);
  // A collections-only change: relabelled, the text untouched.
  assert.equal(outcome.kept.title, before.title);
  assert.equal(outcome.kept.contentHash, before.contentHash);
  assert.deepEqual(changes, [
    { kind: "relabelled", entryIds: [oldest] },
    { kind: "deleted", entryIds: [newest] },
    { kind: "deleted", entryIds: [middle] }
  ]);
  assert.equal(store.getMeta(newest), null);
  assert.equal(store.getMeta(middle), null);
  assert.deepEqual(store.getMeta(oldest)!.collections, [seo.id, growth.id, ads.id]);
  const files = await readdir(knowledgeEntriesDir(appdir));
  assert.deepEqual(files.filter((name) => name.startsWith("ke_")), [`${oldest}.md`]);
  assert.ok(!(await readdir(knowledgeMykgInputDir(appdir))).includes(`${newest}.md`));
});

test("merge: an explicit keep, a new title and a combined body are applied to the kept entry", async (t) => {
  const { appdir, store, changes, seo, ads, oldest, middle } = await threeToMerge(t);
  const outcome = await store.mergeEntries({ ids: [oldest, middle], keep: middle, title: "Comparison pages", body: "Both posts, combined." });
  assert.equal(outcome.kept.id, middle);
  assert.deepEqual(outcome.kept.collections, [ads.id, seo.id]);
  assert.equal(outcome.kept.title, "Comparison pages");
  assert.equal(outcome.kept.body, "Both posts, combined.");
  assert.equal(outcome.kept.linkState, "pending");
  assert.deepEqual(outcome.deleted, [oldest]);
  assert.deepEqual(changes, [
    { kind: "edited", entryIds: [middle] },
    { kind: "deleted", entryIds: [oldest] }
  ]);
  assert.ok((await readFile(join(knowledgeMykgInputDir(appdir), `${middle}.md`), "utf8")).includes("Both posts, combined."));
});

test("merge: a kept entry that already has every collection and gets no new title or text is not rewritten", async (t) => {
  const { appdir, store, changes, seo, growth, oldest, newest } = await threeToMerge(t);
  await store.updateEntry(oldest, { collections: [seo.id, growth.id] });
  changes.length = 0;
  const path = join(knowledgeEntriesDir(appdir), `${oldest}.md`);
  const fileBefore = await readFile(path, "utf8");
  const metaBefore = store.getMeta(oldest)!;
  const outcome = await store.mergeEntries({ ids: [oldest, newest], title: metaBefore.title });
  assert.equal(outcome.keptChanged, false);
  assert.equal(outcome.collectionsChanged, false);
  assert.deepEqual(outcome.deleted, [newest]);
  assert.deepEqual(changes, [{ kind: "deleted", entryIds: [newest] }]);
  assert.equal(await readFile(path, "utf8"), fileBefore);
  assert.equal(store.getMeta(oldest)!.updatedAt, metaBefore.updatedAt);
});

test("merge: entries saved at the same instant keep the smaller id", async (t) => {
  const { open } = await setup(t);
  const { store } = await open();
  await store.createCollection({ name: "SEO" });
  const { results } = await store.save({
    entries: [
      { body: "Alternatives pages convert well for every competitor.", collections: ["SEO"] },
      { body: "Comparison tables beat feature lists on landing pages.", collections: ["SEO"] }
    ]
  });
  const ids = results.map((r) => r.entryId).sort();
  assert.equal(store.getMeta(ids[0]!)!.savedAt, store.getMeta(ids[1]!)!.savedAt);
  const outcome = await store.mergeEntries({ ids: [...ids].reverse() });
  assert.equal(outcome.kept.id, ids[0]);
});

test("merge: refusals are checked before anything changes", async (t) => {
  const { appdir, store, changes, oldest, middle, newest } = await threeToMerge(t);
  const filesBefore = await readdir(knowledgeEntriesDir(appdir));
  const metasBefore = store.listMeta();
  const eleven = [oldest, ...Array.from({ length: 10 }, (_, i) => `ke_${String(i).padStart(12, "0")}`)];
  await rejects(store.mergeEntries({ ids: [oldest] }), "KNOWLEDGE_INVALID", /2 to 10/);
  await rejects(store.mergeEntries({ ids: eleven }), "KNOWLEDGE_INVALID", /2 to 10/);
  await rejects(store.mergeEntries({ ids: [oldest, middle, oldest] }), "KNOWLEDGE_INVALID", /named twice/);
  await rejects(store.mergeEntries({ ids: [oldest, middle], keep: newest }), "KNOWLEDGE_INVALID", /keep must be one of/);
  await rejects(store.mergeEntries({ ids: [oldest, "ke_zzzzzzzzzzzz"] }), "KNOWLEDGE_NOT_FOUND", /ke_zzzzzzzzzzzz/);
  await rejects(store.mergeEntries({ ids: [oldest, middle], title: "x".repeat(KNOWLEDGE_TITLE_MAX + 1) }), "KNOWLEDGE_INVALID");
  await rejects(store.mergeEntries({ ids: [oldest, middle], body: "   " }), "KNOWLEDGE_INVALID");
  await rejects(store.mergeEntries({ ids: [oldest, middle], body: "x".repeat(KNOWLEDGE_ENTRY_MAX_BYTES + 1) }), "KNOWLEDGE_TOO_LARGE");
  assert.deepEqual(changes, []);
  assert.deepEqual(await readdir(knowledgeEntriesDir(appdir)), filesBefore);
  assert.deepEqual(store.listMeta(), metasBefore);
});

test("a retired store (its graph's directory is being replaced) writes nothing more: a write queued behind the retirement is refused busy", async (t) => {
  const { appdir, open } = await setup(t);
  const { store } = await open();
  const first = await store.save({ entries: [{ body: POST, title: "Kept", collections: ["SEO"] }], newCollections: [{ name: "SEO", description: "Search engines" }], sessionId: "sess-1" });
  const id = first.results[0]!.entryId;
  const queued: Promise<unknown>[] = [];
  await store.exclusive(async () => {
    // Asked while the retirement holds the store: it runs after it.
    queued.push(store.updateEntry(id, { title: "Lost" }), store.createCollection({ name: "Late", description: "Too late" }));
    store.retire();
  });
  for (const write of queued) await rejects(write, "KNOWLEDGE_BUSY");
  assert.equal(parseEntryFile(await readFile(join(knowledgeEntriesDir(appdir), `${id}.md`), "utf8"), id).meta.title, "Kept");
  assert.deepEqual(store.listCollections().map((collection) => collection.name), ["SEO"]);
});
