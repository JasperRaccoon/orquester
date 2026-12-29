import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import fs from "node:fs";
import fsPromises from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
import { setImmediate as drain } from "node:timers/promises";
import { chmod, mkdir, mkdtemp, readFile, realpath, readdir, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test, { type TestContext } from "node:test";
import { promisify } from "node:util";
import {
  type EventMessage,
  type SavedPrompt
} from "@orquester/api";
import { Broadcaster } from "./broadcaster.ts";
import Fastify from "fastify";
import {
  SavedPromptError,
  SavedPromptsService,
  publishSavedPromptEvents,
  registerSavedPromptRoutes
} from "./saved-prompts.ts";
import { WorkflowReferenceIndex } from "./workflows/reference-index.ts";

type Logger = { warn: (...args: unknown[]) => void; error: (...args: unknown[]) => void };
const quiet: Logger = { warn: () => {}, error: () => {} };
const exec = promisify(execFile);

async function repository(path: string, remote: string): Promise<void> {
  await exec("git", ["init", "-q", path]);
  await exec("git", ["-C", path, "remote", "add", "origin", remote]);
}

interface Scratch {
  root: string;
  workspacesDir: string;
  file: string;
  /** A fresh service over the same file — a daemon restart. Not loaded. */
  service: (options?: { logger?: Logger }) => SavedPromptsService;
  /** `mkdir -p <workspaces>/<ws>/<name>`; answers the path as the client spells it. */
  project: (ws: string, name: string) => Promise<string>;
  cleanup: () => Promise<void>;
}

async function scratch(): Promise<Scratch> {
  // Resolved: a write renames onto the real path, and a temporary directory can be a symlink (macOS).
  const root = await realpath(await mkdtemp(join(tmpdir(), "orquester-saved-prompts-")));
  const workspacesDir = join(root, "workspaces");
  await mkdir(workspacesDir, { recursive: true });
  const file = join(root, "daemon", "saved-prompts.json");
  return {
    root,
    workspacesDir,
    file,
    service: (options = {}) =>
      new SavedPromptsService({
        file,
        workspacesDir: () => workspacesDir,
        fsRoot: () => workspacesDir,
        logger: options.logger ?? quiet
      }),
    project: async (ws, name) => {
      const path = join(workspacesDir, ws, name);
      await mkdir(path, { recursive: true });
      return path;
    },
    cleanup: () => rm(root, { recursive: true, force: true })
  };
}

/** Write `saved-prompts.json` by hand (a file some earlier run left). */
async function writeLibrary(s: Scratch, content: unknown): Promise<void> {
  await mkdir(dirname(s.file), { recursive: true });
  await writeFile(s.file, typeof content === "string" ? content : JSON.stringify(content), "utf8");
}

/** A loaded service over an EMPTY library — past its first run, so nothing is seeded. */
async function emptyService(
  s: Scratch,
  options?: { logger?: Logger }
): Promise<SavedPromptsService> {
  await writeLibrary(s, { version: 1, prompts: [] });
  const service = s.service(options);
  await service.load();
  return service;
}

async function onDisk(s: Scratch): Promise<{ version: number; prompts: Array<Record<string, unknown>> }> {
  return JSON.parse(await readFile(s.file, "utf8"));
}

function clock(t: TestContext, startIso = "2026-09-27T10:00:00.000Z") {
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse(startIso) });
  return {
    advance: (ms = 60_000) => {
      t.mock.timers.tick(ms);
    },
    iso: () => new Date().toISOString()
  };
}

type Recorded = { type: "upserted"; prompt: SavedPrompt } | { type: "deleted"; id: string; projectPath: string | null };

function recordEvents(service: SavedPromptsService): Recorded[] {
  const events: Recorded[] = [];
  service.lifecycle.on("upserted", (prompt: SavedPrompt) => events.push({ type: "upserted", prompt }));
  service.lifecycle.on("deleted", (payload: { id: string; projectPath: string | null }) =>
    events.push({ type: "deleted", ...payload })
  );
  return events;
}

async function refuses(
  promise: Promise<unknown>,
  status: number,
  code: string
): Promise<void> {
  await assert.rejects(promise, (error: unknown) => {
    assert.ok(error instanceof SavedPromptError, `expected a SavedPromptError, got ${String(error)}`);
    assert.equal(error.status, status, error.message);
    assert.equal(error.code, code, error.message);
    return true;
  });
}

/** A valid on-disk record, as a build of this feature writes it. */
function storedRecord(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "p-1",
    title: "Stored",
    description: "",
    body: "Do the thing",
    tags: [],
    projectPath: null,
    pinned: false,
    createdAt: "2026-09-01T00:00:00.000Z",
    updatedAt: "2026-09-01T00:00:00.000Z",
    lastUsedAt: null,
    useCount: 0,
    ...overrides
  };
}

// --- First run / seeding --------------------------------------------------------

test("first-run starter prompts are usable global records persisted before mutation", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = s.service();
  await service.load();

  const prompts = (await service.list(null)).prompts;
  assert.ok(prompts.length > 0, "a new library includes starter prompts");
  assert.equal(new Set(prompts.map((prompt) => prompt.id)).size, prompts.length);
  for (const prompt of prompts) {
    assert.ok(prompt.title.trim() && prompt.body.trim(), "starters can be selected and inserted");
    assert.equal(prompt.projectPath, null);
    assert.equal(prompt.lastUsedAt, null);
    assert.equal(prompt.useCount, 0);
  }
  const written = await onDisk(s);
  assert.equal(written.version, 1);
  assert.deepEqual(written.prompts, prompts);
  assert.equal((await stat(s.file)).mode & 0o777, 0o600);
});

test("the starters are seeded once: after deleting them, restarts never bring them back", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const first = s.service();
  await first.load();
  for (const prompt of (await first.list(null)).prompts) {
    await first.delete(prompt.id);
  }

  for (let boot = 0; boot < 2; boot++) {
    const restarted = s.service();
    await restarted.load();
    assert.deepEqual((await restarted.list(null)).prompts, [], `boot ${boot + 2} must not re-seed`);
  }
  assert.deepEqual(await onDisk(s), { version: 1, prompts: [] });
});

// --- A file this build cannot use ------------------------------------------------

test("a corrupt file is moved aside byte for byte, and the library starts empty — not seeded", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  await writeLibrary(s, "{ not json");
  clock(t, "2026-09-27T10:11:12.345Z");
  const service = s.service();
  await service.load();

  assert.deepEqual((await service.list(null)).prompts, [], "nothing is seeded over a library that may hold the user's prompts");
  const aside = join(dirname(s.file), "saved-prompts.json.corrupt-2026-09-27T10-11-12-345Z");
  assert.equal(await readFile(aside, "utf8"), "{ not json", "the corrupt file is recoverable, untouched");
  // The empty library is written in its place — the file is the "seeded" marker,
  // so a restart must not seed the starters either.
  assert.deepEqual(await onDisk(s), { version: 1, prompts: [] });
  const restarted = s.service();
  await restarted.load();
  assert.deepEqual((await restarted.list(null)).prompts, []);
});

test("an unknown version, or a file that is not a library at all, is treated as corrupt", async (t) => {
  for (const content of [
    { version: 2, prompts: [storedRecord()] },
    { version: 1, prompts: "all of them" },
    [storedRecord()],
    "null"
  ]) {
    const s = await scratch();
    t.after(s.cleanup);
    const raw = typeof content === "string" ? content : JSON.stringify(content);
    await writeLibrary(s, raw);
    const service = s.service();
    await service.load();
    assert.deepEqual((await service.list(null)).prompts, [], `${raw}: starts empty, unseeded`);
    const names = await readdir(dirname(s.file));
    const aside = names.filter((name) => name.startsWith("saved-prompts.json.corrupt-"));
    assert.equal(aside.length, 1, `${raw}: moved aside`);
    assert.equal(await readFile(join(dirname(s.file), aside[0]), "utf8"), raw);
  }
});

test("a corrupt file that cannot be moved aside makes the library read-only", { skip: process.getuid?.() === 0 }, async (t) => {
  const s = await scratch();
  t.after(async () => {
    await chmod(dirname(s.file), 0o700).catch(() => undefined);
    await s.cleanup();
  });
  await writeLibrary(s, "{ not json");
  // A read-only directory: the file can be read but not renamed or replaced.
  await chmod(dirname(s.file), 0o500);
  const service = s.service();
  await service.load();

  // Even with the directory writable again, this run saves nothing — and says
  // so: a mutation is refused before it touches memory, never "saved" in memory only.
  await chmod(dirname(s.file), 0o700);
  const events = recordEvents(service);
  await refuses(
    service.create({ title: "T", body: "x", projectPath: null }),
    503,
    "SAVED_PROMPTS_UNAVAILABLE"
  );
  assert.deepEqual((await service.list(null)).prompts, [], "nothing reached memory");
  assert.deepEqual(events, []);
  assert.equal(await readFile(s.file, "utf8"), "{ not json", "the original is untouched");
});

test("a file that cannot be READ is left where it is, and the library is read-only", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  // A directory where the file should be: every read fails (EISDIR), for root too.
  await mkdir(s.file, { recursive: true });
  await writeFile(join(s.file, "keep.txt"), "the user's", "utf8");
  const service = s.service();
  await service.load();

  const events = recordEvents(service);
  assert.deepEqual((await service.list(null)).prompts, [], "reads still answer: an empty library, not seeded");
  for (const mutation of [
    () => service.create({ title: "T", body: "x", projectPath: null }),
    () => service.update("any", { title: "x" }),
    () => service.markUsed("any"),
    () => service.delete("any")
  ]) {
    await refuses(mutation(), 503, "SAVED_PROMPTS_UNAVAILABLE");
  }
  // A cascade has nothing to remove, and must not fail the delete it follows.
  await service.deleteForProject(join(s.workspacesDir, "acme", "site"));
  await service.deleteForWorkspace(join(s.workspacesDir, "acme"));
  assert.deepEqual(events, []);

  assert.deepEqual(await readdir(dirname(s.file)), ["saved-prompts.json"], "not moved aside");
  assert.equal(await readFile(join(s.file, "keep.txt"), "utf8"), "the user's", "not written over");
});

test("an unreadable (permission-denied) library is never moved or replaced", { skip: process.getuid?.() === 0 }, async (t) => {
  const s = await scratch();
  t.after(async () => {
    await chmod(s.file, 0o600).catch(() => undefined);
    await s.cleanup();
  });
  const library = JSON.stringify({ version: 1, prompts: [storedRecord()] });
  await writeLibrary(s, library);
  await chmod(s.file, 0o000);
  const service = s.service();
  await service.load();

  await refuses(
    service.create({ title: "T", body: "x", projectPath: null }),
    503,
    "SAVED_PROMPTS_UNAVAILABLE"
  );
  await chmod(s.file, 0o600);
  assert.equal(await readFile(s.file, "utf8"), library, "a possibly-valid library stays exactly as it was");
  assert.deepEqual(await readdir(dirname(s.file)), ["saved-prompts.json"], "and where it was");
});

test("the tolerant read sets aside only the malformed prompts, and keeps what a newer build added", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const long = "x".repeat(120 * 4);
  await writeLibrary(s, {
    version: 1,
    prompts: [
      storedRecord({ id: "good", color: "teal" }),
      storedRecord({ id: "" }),
      storedRecord({ id: "bad-title", title: 42 }),
      storedRecord({ id: "bad-stamp", createdAt: "yesterday" }),
      "garbage",
      null,
      storedRecord({ id: "good", title: "A duplicate id keeps the first record" }),
      // Written before the optional fields existed: they default.
      { id: "minimal", title: "Minimal", body: "b", createdAt: "2026-09-01T00:00:00.000Z", updatedAt: "2026-09-01T00:00:00.000Z" },
      // Shape is checked, never the editor's limits: another build's longer title survives.
      storedRecord({ id: "long", title: long })
    ]
  });
  const service = s.service();
  await service.load();

  const prompts = (await service.list(null)).prompts;
  assert.deepEqual(prompts.map((p) => p.id), ["good", "minimal", "long"]);
  assert.equal(prompts[0].title, "Stored", "the first record for a duplicated id wins");
  assert.deepEqual(
    { ...prompts[1] },
    {
      id: "minimal",
      title: "Minimal",
      description: "",
      body: "b",
      tags: [],
      projectPath: null,
      pinned: false,
      createdAt: "2026-09-01T00:00:00.000Z",
      updatedAt: "2026-09-01T00:00:00.000Z",
      lastUsedAt: null,
      useCount: 0
    }
  );
  assert.equal(prompts[2].title, long);
  assert.deepEqual(
    (await readdir(dirname(s.file))).filter((name) => name.includes("corrupt")),
    [],
    "a partly bad file is not corrupt"
  );

  // A field this build does not know survives the next rewrite (a rollback must not erase it).
  await service.update("good", { pinned: true });
  const rewritten = (await onDisk(s)).prompts.find((p) => p.id === "good");
  assert.equal(rewritten?.color, "teal");
  assert.equal(rewritten?.pinned, true);
});

test("entries this build cannot read, and unknown top-level keys, survive every write untouched", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  // A record in a newer shape (object tags), in a project a cascade will delete…
  const newer = storedRecord({ id: "newer", projectPath: site, tags: [{ name: "Review", color: "teal" }] });
  // …and a second record under an id the library already has (a hand edit).
  const duplicate = storedRecord({ id: "kept", title: "A second record under a used id" });
  const order = ["newer", "kept"];
  const layout = { collapsed: { pinned: false }, width: 320 };
  await writeLibrary(s, { version: 1, order, prompts: [storedRecord({ id: "kept" }), newer, duplicate], layout });
  const service = s.service();
  await service.load();
  assert.deepEqual((await service.list(site)).prompts.map((p) => p.id), ["kept"], "neither is listed");

  const untouched = async (step: string) => {
    const file = JSON.parse(await readFile(s.file, "utf8")) as {
      prompts: unknown[];
      order?: unknown;
      layout?: unknown;
    };
    assert.equal(JSON.stringify(file.order), JSON.stringify(order), `${step}: the unknown key "order"`);
    assert.equal(JSON.stringify(file.layout), JSON.stringify(layout), `${step}: the unknown key "layout"`);
    assert.deepEqual(
      file.prompts.slice(-2).map((entry) => JSON.stringify(entry)),
      [JSON.stringify(newer), JSON.stringify(duplicate)],
      `${step}: the unreadable entries, verbatim, after the library`
    );
  };

  const created = await service.create({ title: "New", body: "b", projectPath: null });
  await untouched("create");
  await service.update("kept", { pinned: true });
  await untouched("update");
  await service.markUsed(created.id);
  await untouched("markUsed");
  await service.delete(created.id);
  await untouched("delete");
  // The cascade cannot read the newer record, so it cannot know it is the project's: it stays.
  await service.deleteForProject(site);
  await untouched("cascade");
  assert.deepEqual(
    (await onDisk(s)).prompts.map((entry) => entry.id),
    ["kept", "newer", "kept"],
    "the library first, then what this build cannot read"
  );

  // And the next build that CAN read the newer shape still finds everything.
  const restarted = s.service();
  await restarted.load();
  await untouched("restart");
});

// --- Create / validation --------------------------------------------------------

test("create answers the whole record, writes it, and announces it", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const time = clock(t);
  const service = await emptyService(s);
  const events = recordEvents(service);

  const created = await service.create({
    title: "  Explain  ",
    body: "  Explain {project}\n\n",
    projectPath: null
  });
  assert.deepEqual(
    { ...created, id: "<id>" },
    {
      id: "<id>",
      title: "Explain",
      description: "",
      body: "  Explain {project}\n\n",
      tags: [],
      projectPath: null,
      pinned: false,
      createdAt: time.iso(),
      updatedAt: time.iso(),
      lastUsedAt: null,
      useCount: 0
    },
    "title trimmed; body kept exactly as written; defaults filled"
  );
  assert.deepEqual(events, [{ type: "upserted", prompt: created }]);
  assert.deepEqual((await onDisk(s)).prompts, [{ ...created }]);

  // An omitted projectPath is a global prompt too.
  const implicit = await service.create({ title: "No scope", body: "b" } as never);
  assert.equal(implicit.projectPath, null);
});

test("field limits are enforced with 400 INVALID_REQUEST", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const base = { title: "T", body: "B", projectPath: null };
  const create = (overrides: Record<string, unknown>) => service.create({ ...base, ...overrides } as never);

  await refuses(service.create(null as never), 400, "INVALID_REQUEST");
  await refuses(service.create([] as never), 400, "INVALID_REQUEST");

  await refuses(create({ title: undefined }), 400, "INVALID_REQUEST");
  await refuses(create({ title: "   " }), 400, "INVALID_REQUEST");
  await refuses(
    create({ title: "t".repeat(120 + 1) }),
    400,
    "INVALID_REQUEST"
  );
  // The limit applies after trimming.
  assert.equal(
    (await create({ title: ` ${"t".repeat(120)} ` })).title.length,
    120
  );

  await refuses(create({ body: 7 }), 400, "INVALID_REQUEST");
  await refuses(create({ body: " \n\t " }), 400, "INVALID_REQUEST");
  await refuses(
    create({ body: "b".repeat(32_000 + 1) }),
    400,
    "INVALID_REQUEST"
  );
  assert.equal((await create({ body: "b".repeat(32_000) })).body.length, 32_000);

  await refuses(create({ description: null }), 400, "INVALID_REQUEST");
  await refuses(
    create({ description: "d".repeat(300 + 1) }),
    400,
    "INVALID_REQUEST"
  );
  assert.equal(
    (await create({ description: `  ${"d".repeat(300)}\n` })).description.length,
    300
  );

  await refuses(create({ pinned: "true" }), 400, "INVALID_REQUEST");
  assert.equal((await create({ pinned: true })).pinned, true);

  await refuses(create({ projectPath: 5 }), 400, "INVALID_PROJECT_PATH");
});

test("tags are trimmed, blanks dropped, deduplicated case-insensitively (first spelling), then limited", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const withTags = (tags: unknown) => service.create({ title: "T", body: "B", projectPath: null, tags } as never);

  assert.deepEqual(
    (await withTags(["  Review ", "review", "", "   ", "Plan", "PLAN", "x"])).tags,
    ["Review", "Plan", "x"]
  );
  assert.deepEqual((await withTags([])).tags, []);

  const longest = "t".repeat(24);
  assert.deepEqual((await withTags([` ${longest} `])).tags, [longest]);
  await refuses(
    withTags([`${longest}t`]),
    400,
    "INVALID_REQUEST"
  );

  const six = Array.from({ length: 6 }, (_, i) => `tag${i}`);
  assert.deepEqual((await withTags(six)).tags, six);
  await refuses(withTags([...six, "one-more"]), 400, "INVALID_REQUEST");
  // Duplicates collapse BEFORE the count: seven spellings of six tags are fine.
  assert.deepEqual((await withTags([...six, "TAG0"])).tags, six);

  await refuses(withTags("Review"), 400, "INVALID_REQUEST");
  await refuses(withTags(["ok", 3]), 400, "INVALID_REQUEST");
});

test("a create past the library limit is a 409 SAVED_PROMPTS_FULL", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  await writeLibrary(s, {
    version: 1,
    prompts: [
      ...Array.from({ length: 1_000 - 1 }, (_, i) => storedRecord({ id: `p-${i}` })),
      // What this build cannot read takes no slot: it is not in the library.
      "garbage",
      storedRecord({ id: "newer", tags: [{ name: "Review" }] })
    ]
  });
  const service = s.service();
  await service.load();
  const events = recordEvents(service);

  await service.create({ title: "The last slot", body: "b", projectPath: null });
  await refuses(
    service.create({ title: "One too many", body: "b", projectPath: null }),
    409,
    "SAVED_PROMPTS_FULL"
  );
  assert.equal(events.length, 1, "a refused create announces nothing");
  assert.equal((await onDisk(s)).prompts.length, 1_000 + 2, "the unreadable two are still in the file");

  await service.delete("p-0");
  await service.create({ title: "Room again", body: "b", projectPath: null });
});

// --- Update / used / delete -------------------------------------------------------

test("update changes only what the patch names, stamps updatedAt, and announces it", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const time = clock(t);
  const service = await emptyService(s);
  const project = await s.project("acme", "site");
  const original = await service.create({ title: "T", body: "B", tags: ["a"], projectPath: null });
  const events = recordEvents(service);

  time.advance();
  const updated = await service.update(original.id, { title: " Renamed ", tags: ["b", "B"], projectPath: project });
  assert.equal(updated.title, "Renamed");
  assert.deepEqual(updated.tags, ["b"]);
  assert.equal(updated.body, "B", "untouched");
  assert.equal(updated.projectPath, project, "moved into the project");
  assert.equal(updated.createdAt, original.createdAt);
  assert.equal(updated.updatedAt, time.iso());
  assert.deepEqual(events, [{ type: "upserted", prompt: updated }]);
  assert.equal(original.title, "T", "records are replaced, never mutated in place");

  // Back to global.
  time.advance();
  assert.equal((await service.update(original.id, { projectPath: null })).projectPath, null);

  // A patch that changes nothing is not an edit: same record, no stamp, no write, no event.
  const previousStamp = service.get(original.id)?.updatedAt;
  events.length = 0;
  time.advance();
  const unchanged = await service.update(original.id, { title: "Renamed", tags: ["b"], pinned: false });
  assert.equal(unchanged.updatedAt, previousStamp);
  assert.deepEqual(events, []);

  await refuses(service.update(original.id, { title: "" }), 400, "INVALID_REQUEST");
  await refuses(service.update(original.id, { projectPath: "/etc" }), 400, "INVALID_PROJECT_PATH");
  await refuses(service.update("nope", { title: "x" }), 404, "SAVED_PROMPT_NOT_FOUND");
  // An unknown id is a 404 even when the patch is also bad.
  await refuses(service.update("nope", { title: "" }), 404, "SAVED_PROMPT_NOT_FOUND");

  const reloaded = s.service();
  await reloaded.load();
  assert.equal(reloaded.get(original.id)?.title, "Renamed", "persisted");
});

test("marking a prompt used stamps lastUsedAt and counts, without touching updatedAt", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const time = clock(t);
  const service = await emptyService(s);
  const created = await service.create({ title: "T", body: "B", projectPath: null });
  const events = recordEvents(service);

  time.advance();
  const once = await service.markUsed(created.id);
  time.advance();
  const twice = await service.markUsed(created.id);
  assert.equal(once.useCount, 1);
  assert.equal(twice.useCount, 2);
  assert.equal(twice.lastUsedAt, time.iso());
  assert.equal(twice.updatedAt, created.updatedAt, "using a prompt is not editing it");
  assert.deepEqual(
    events.map((e) => e.type),
    ["upserted", "upserted"]
  );
  await refuses(service.markUsed("nope"), 404, "SAVED_PROMPT_NOT_FOUND");

  const reloaded = s.service();
  await reloaded.load();
  assert.equal(reloaded.get(created.id)?.useCount, 2, "persisted");
});

test("delete removes the prompt, writes, and announces its id and scope", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const project = await s.project("acme", "site");
  const kept = await service.create({ title: "Kept", body: "B", projectPath: null });
  const gone = await service.create({ title: "Gone", body: "B", projectPath: project });
  const events = recordEvents(service);

  await service.delete(gone.id);
  assert.deepEqual(events, [{ type: "deleted", id: gone.id, projectPath: project }]);
  assert.deepEqual((await service.list(project)).prompts.map((p) => p.id), [kept.id]);
  assert.deepEqual((await onDisk(s)).prompts.map((p) => p.id), [kept.id]);
  await refuses(service.delete(gone.id), 404, "SAVED_PROMPT_NOT_FOUND");
});

test("overlapping mutations are all on disk, in their final state", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const created = await Promise.all(
    Array.from({ length: 25 }, (_, i) => service.create({ title: `P${i}`, body: "B", projectPath: null }))
  );
  await Promise.all(created.slice(0, 10).map((p) => service.markUsed(p.id)));
  // Keep the first deletion's atomic rename pending while later deletions queue. The steps before
  // a write opens its temporary file are synchronous here, so one event-loop drain takes every
  // deletion that does not wait for the library's write chain up to its open.
  for (const method of ["realpath", "stat", "mkdir"] as const) {
    const original = fsPromises[method];
    t.mock.method(fsPromises, method, async (...args: unknown[]) => {
      if (args[0] === s.file || args[0] === dirname(s.file)) return Reflect.apply(fs[`${method}Sync`], fs, args);
      return Reflect.apply(original, fsPromises, args);
    });
  }
  let opened = 0;
  const originalOpen = fsPromises.open;
  t.mock.method(fsPromises, "open", (...args: Parameters<typeof originalOpen>) => {
    if (String(args[0]).startsWith(`${s.file}.`)) opened += 1;
    return originalOpen(...args);
  });
  let entered!: () => void;
  let release!: () => void;
  const pendingRename = new Promise<void>((resolve) => { entered = resolve; });
  const released = new Promise<void>((resolve) => { release = resolve; });
  let held = false;
  const originalRename = fsPromises.rename;
  t.mock.method(fsPromises, "rename", async (from: fs.PathLike, to: fs.PathLike) => {
    if (to !== s.file) return originalRename(from, to);
    if (!held) {
      held = true;
      entered();
      await released;
    }
    return originalRename(from, to);
  });
  syncBuiltinESMExports();
  t.after(() => { t.mock.restoreAll(); syncBuiltinESMExports(); });
  const deleted = Promise.all(created.slice(20).map((p) => service.delete(p.id)));
  await pendingRename;
  await drain();
  const writing = opened;
  release();
  await deleted;
  assert.equal(writing, 1, "a deletion was written beside the earlier write");

  const reloaded = s.service();
  await reloaded.load();
  const byId = new Map((await reloaded.list(null)).prompts.map((p) => [p.id, p]));
  assert.equal(byId.size, 20);
  for (const [i, prompt] of created.entries()) {
    if (i >= 20) {
      assert.equal(byId.has(prompt.id), false, `P${i} was deleted`);
    } else {
      assert.equal(byId.get(prompt.id)?.useCount, i < 10 ? 1 : 0, `P${i}`);
    }
  }
});

// --- Project scope ---------------------------------------------------------------

test("a project path must be <workspaces>/<workspace>/<project>, inside the sandbox, an existing directory", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const site = await s.project("acme", "site");
  const outside = join(s.root, "outside", "proj");
  await mkdir(outside, { recursive: true });
  await writeFile(join(s.workspacesDir, "acme", "notes.md"), "not a project", "utf8");
  await symlink(outside, join(s.workspacesDir, "acme", "escape"));
  await symlink(site, join(s.workspacesDir, "acme", "alias"));

  // Accepted, and stored spelled the way the client spells the project (never the realpath).
  assert.equal(await service.resolveProjectPath(site), site);
  assert.equal(await service.resolveProjectPath(`${site}/`), site, "no trailing slash");
  assert.equal(await service.resolveProjectPath(join(s.workspacesDir, "acme", "x", "..", "site")), site);
  const alias = join(s.workspacesDir, "acme", "alias");
  assert.equal(await service.resolveProjectPath(alias), alias, "a symlink inside the sandbox keeps its own path");

  const rejected: unknown[] = [
    "acme/site",
    "",
    42,
    s.workspacesDir,
    join(s.workspacesDir, "acme"),
    join(site, "src"),
    outside,
    join(s.workspacesDir, "acme", "..", "..", "outside", "proj"),
    join(s.workspacesDir, "acme", ".git"),
    join(s.workspacesDir, "acme", "escape"),
    join(s.workspacesDir, "acme", "ghost"),
    join(s.workspacesDir, "acme", "notes.md"),
  ];
  for (const value of rejected) {
    await refuses(service.resolveProjectPath(value), 400, "INVALID_PROJECT_PATH");
    await refuses(
      service.create({ title: "T", body: "B", projectPath: value as string }),
      400,
      "INVALID_PROJECT_PATH"
    );
  }
  assert.deepEqual((await service.list(null)).prompts, [], "no refused create stored anything");
});

test("list answers the global prompts plus the named project's own, and validates the project", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const site = await s.project("acme", "site");
  const docs = await s.project("acme", "docs");
  const global = await service.create({ title: "Global", body: "B", projectPath: null });
  const mine = await service.create({ title: "Site", body: "B", projectPath: `${site}/` });
  await service.create({ title: "Docs", body: "B", projectPath: docs });

  assert.equal(mine.projectPath, site);
  assert.deepEqual((await service.list(null)).prompts.map((p) => p.id), [global.id]);
  assert.deepEqual(
    (await service.list(site)).prompts.map((p) => p.id),
    [global.id, mine.id]
  );
  await refuses(service.list(join(s.root, "outside")), 400, "INVALID_PROJECT_PATH");

  // A project that is gone is no longer a valid scope.
  await rm(site, { recursive: true, force: true });
  await refuses(service.list(site), 400, "INVALID_PROJECT_PATH");
});

test("project prompts are shared by normalized origin across checkouts and workspaces", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  const clone = await s.project("other", "site2");
  const unrelated = await s.project("acme", "unrelated");
  await repository(site, "git@github.com:Acme/Site.git");
  await repository(clone, "https://github.com/acme/site/");
  await repository(unrelated, "https://github.com/elsewhere/site.git");
  const service = await emptyService(s);
  const global = await service.create({ title: "Global", body: "B", projectPath: null });
  const shared = await service.create({ title: "Shared", body: "B", projectPath: site });
  const fromClone = await service.create({ title: "Clone", body: "B", projectPath: clone });

  assert.equal(shared.repoKey, "github.com/acme/site");
  for (const path of [site, clone]) {
    assert.deepEqual(await service.list(path), {
      projectRepoKey: "github.com/acme/site", prompts: [global, shared, fromClone]
    });
  }
  assert.deepEqual((await service.list(unrelated)).prompts, [global]);
  assert.deepEqual((await service.list(null)).prompts, [global]);

  await service.update(shared.id, { title: "Edited", pinned: true });
  const used = await service.markUsed(shared.id);
  assert.equal((await service.list(clone)).prompts.find((p) => p.id === shared.id), used);
  assert.equal(used.title, "Edited");
  assert.equal(used.useCount, 1);
  await service.delete(shared.id);
  assert.deepEqual((await service.list(site)).prompts, [global, fromClone]);
});

test("legacy prompts gain durable repository scope without losing fields or metadata", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  const clone = await s.project("other", "site2");
  await repository(site, "https://test-token@github.com/acme/site.git");
  await repository(clone, "ssh://git@github.com/acme/site.git");
  const legacy = storedRecord({ projectPath: site, useCount: 7, color: "teal" });
  const unknown = { id: "future", future: true };
  await writeLibrary(s, { version: 1, prompts: [legacy, unknown], layout: { width: 320 } });
  const service = s.service();
  await service.load();
  const migrated = { ...legacy, repoKey: "github.com/acme/site" };
  assert.deepEqual((await service.list(clone)).prompts, [migrated]);
  assert.deepEqual(await onDisk(s), {
    version: 1, prompts: [migrated, unknown], layout: { width: 320 }
  });
  assert.equal((await readFile(s.file, "utf8")).includes("test-token"), false);

  await rm(site, { recursive: true });
  await service.deleteForProject(site);
  await service.deleteForWorkspace(join(s.workspacesDir, "acme"));
  const restarted = s.service();
  await restarted.load();
  assert.deepEqual((await restarted.list(clone)).prompts, [migrated], "scope survives losing the original checkout");
});

test("a remote added after saving shares the prompt; moving scope resets repository identity", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  const clone = await s.project("acme", "site2");
  const other = await s.project("acme", "other");
  const service = await emptyService(s);
  const saved = await service.create({ title: "T", body: "B", projectPath: site });
  await repository(site, "git@github.com:acme/site.git");
  await repository(clone, "https://github.com/acme/site.git");
  await repository(other, "https://github.com/acme/other.git");
  const events = recordEvents(service);
  assert.deepEqual((await service.list(clone)).prompts.map((p) => p.id), [saved.id]);
  assert.equal(events[0]?.type, "upserted", "clients hear the repository binding");

  await exec("git", ["-C", site, "remote", "set-url", "origin", "https://github.com/acme/other.git"]);
  // Its own folder still lists it (a stale key never orphans a prompt); the key itself is not rewritten.
  assert.deepEqual((await service.list(site)).prompts.map((p) => [p.id, p.repoKey]), [[saved.id, "github.com/acme/site"]]);
  assert.deepEqual((await service.list(clone)).prompts.map((p) => p.id), [saved.id]);
  const moved = await service.update(saved.id, { projectPath: other });
  assert.equal(moved.repoKey, "github.com/acme/other");
  assert.deepEqual((await service.list(clone)).prompts, []);
  assert.deepEqual((await service.list(site)).prompts, [moved]);
  const global = await service.update(saved.id, { projectPath: null });
  assert.equal(global.repoKey, null);
  assert.deepEqual((await service.list(null)).prompts, [global]);
});

test("repository migration never reads Git config outside the project sandbox", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  const outside = join(s.root, "outside");
  const escaped = join(s.workspacesDir, "acme", "escape");
  await mkdir(outside);
  await symlink(outside, escaped, "dir");
  const records = [
    storedRecord({ id: "valid", projectPath: site }),
    storedRecord({ id: "outside", projectPath: outside }),
    storedRecord({ id: "escaped", projectPath: escaped })
  ];
  await writeLibrary(s, { version: 1, prompts: records });
  const reads: string[] = [];
  const service = new SavedPromptsService({
    file: s.file, workspacesDir: () => s.workspacesDir, fsRoot: () => s.workspacesDir, logger: quiet,
    git: { topLevel: async (path) => path, remoteUrl: async (path) => { reads.push(path); return "https://github.com/acme/site.git"; } }
  });
  await service.load();
  assert.deepEqual(reads, [site]);
  assert.deepEqual((await onDisk(s)).prompts, [
    { ...records[0], repoKey: "github.com/acme/site" }, records[1], records[2]
  ]);
});

test("repository prompts are shared with Git worktrees", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  const worktree = join(s.workspacesDir, "acme", "site2");
  await repository(site, "git@github.com:acme/site.git");
  await exec("git", ["-C", site, "-c", "user.name=Test", "-c", "user.email=test@example.test", "commit", "--allow-empty", "-qm", "Initial"]);
  await exec("git", ["-C", site, "worktree", "add", "-qb", "feature", worktree]);
  const service = await emptyService(s);
  const saved = await service.create({ title: "T", body: "B", projectPath: site });
  assert.deepEqual((await service.list(worktree)).prompts, [saved]);
});

test("only a project that is its repository's top level has a repository key: a plain folder inside a repository, or a repository without an origin, keeps folder scope", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  await repository(site, "git@github.com:acme/site.git");
  // The workspace directory is itself a repository with an origin; `plain` is a folder inside it.
  await repository(join(s.workspacesDir, "acme"), "git@github.com:acme/monorepo.git");
  const plain = await s.project("acme", "plain");
  const sibling = await s.project("acme", "plain-2");
  const bare = await s.project("acme", "bare");
  await exec("git", ["init", "-q", bare]);
  // A symlinked spelling of a top-level checkout still counts (compared after realpath).
  await symlink(site, join(s.workspacesDir, "acme", "site-link"), "dir");
  const link = join(s.workspacesDir, "acme", "site-link");
  const service = await emptyService(s);
  assert.equal((await service.list(site)).projectRepoKey, "github.com/acme/site");
  assert.equal((await service.list(link)).projectRepoKey, "github.com/acme/site");
  for (const project of [plain, bare]) {
    assert.equal("projectRepoKey" in (await service.list(project)), false, project);
    assert.equal("repoKey" in (await service.create({ title: "F", body: "B", projectPath: project })), false, project);
  }
  // So the two plain folders share nothing: each lists only its own folder prompt.
  await service.create({ title: "Sibling", body: "B", projectPath: sibling });
  assert.deepEqual((await service.list(plain)).prompts.map((prompt) => prompt.projectPath), [plain]);
  assert.equal((await service.create({ title: "R", body: "B", projectPath: site })).repoKey, "github.com/acme/site");
});

test("a stale stored key never orphans a prompt: its own folder lists it, other checkouts of the folder's repository do not, nothing is rewritten", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const site = await s.project("acme", "site");
  const clone = await s.project("other", "site2");
  await repository(site, "git@github.com:acme/site.git");
  await repository(clone, "https://github.com/acme/site.git");
  const stale = storedRecord({ id: "stale", projectPath: site, repoKey: "github.com/acme/old-name" });
  await writeLibrary(s, { version: 1, prompts: [stale] });
  const service = s.service();
  await service.load();
  const listed = await service.list(site);
  assert.equal(listed.projectRepoKey, "github.com/acme/site");
  assert.deepEqual(listed.prompts.map((prompt) => prompt.id), ["stale"]);
  assert.deepEqual((await service.list(clone)).prompts, [], "the key is not the clone's: nothing shared");
  assert.deepEqual((await onDisk(s)).prompts, [stale], "no data rewrite");
});

test("a read-only list upgrades no record (no write, no event); a normal list then binds it", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const late = join(s.workspacesDir, "acme", "late");
  // Saved while the folder existed; missing at load, so the library could not key it then.
  const legacy = storedRecord({ id: "legacy", projectPath: late });
  await writeLibrary(s, { version: 1, prompts: [legacy] });
  const service = s.service();
  await service.load();
  await s.project("acme", "late");
  await repository(late, "git@github.com:acme/late.git");
  const events = recordEvents(service);
  const looked = await service.list(late, { readOnly: true });
  assert.equal(looked.projectRepoKey, "github.com/acme/late");
  assert.deepEqual(looked.prompts.map((prompt) => [prompt.id, prompt.repoKey]), [["legacy", undefined]]);
  assert.deepEqual(events, []);
  assert.deepEqual((await onDisk(s)).prompts, [legacy]);
  await service.list(late);
  assert.equal(service.get("legacy")?.repoKey, "github.com/acme/late");
  assert.equal(events.length, 1);
});

test("deleting a project or a workspace takes its folder prompts along, announcing each one", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const site = await s.project("acme", "site");
  const docs = await s.project("acme", "docs");
  const other = await s.project("other", "site");
  // A workspace whose name merely starts with "acme" is a different workspace.
  const lookalike = await s.project("acme2", "site");
  const global = await service.create({ title: "Global", body: "B", projectPath: null });
  const siteA = await service.create({ title: "Site A", body: "B", projectPath: site });
  const siteB = await service.create({ title: "Site B", body: "B", projectPath: site });
  const docsA = await service.create({ title: "Docs", body: "B", projectPath: docs });
  const otherA = await service.create({ title: "Other", body: "B", projectPath: other });
  const lookalikeA = await service.create({ title: "Lookalike", body: "B", projectPath: lookalike });
  const events = recordEvents(service);

  await service.deleteForProject(site);
  assert.deepEqual(events, [
    { type: "deleted", id: siteA.id, projectPath: site },
    { type: "deleted", id: siteB.id, projectPath: site }
  ]);
  assert.deepEqual(
    (await onDisk(s)).prompts.map((p) => p.id),
    [global.id, docsA.id, otherA.id, lookalikeA.id]
  );

  events.length = 0;
  await service.deleteForWorkspace(join(s.workspacesDir, "acme"));
  assert.deepEqual(events, [{ type: "deleted", id: docsA.id, projectPath: docs }]);

  events.length = 0;
  await service.deleteForProject(site);
  await service.deleteForWorkspace(join(s.workspacesDir, "nothing-here"));
  assert.deepEqual(events, [], "a cascade with nothing to remove announces nothing");

  const reloaded = s.service();
  await reloaded.load();
  assert.deepEqual(
    [...(await reloaded.list(null)).prompts, ...(await reloaded.list(other)).prompts, ...(await reloaded.list(lookalike)).prompts]
      .map((p) => p.id)
      .filter((id, i, all) => all.indexOf(id) === i),
    [global.id, otherA.id, lookalikeA.id]
  );
});

// --- The bus ------------------------------------------------------------------------

test("upserts and deletions reach the /events bus on the saved-prompts channel", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const broadcaster = new Broadcaster();
  const seen: EventMessage[] = [];
  broadcaster.add({ send: (data) => seen.push(JSON.parse(data) as EventMessage) });
  publishSavedPromptEvents(service, broadcaster);

  const created = await service.create({ title: "T", body: "B", projectPath: null });
  await service.delete(created.id);

  assert.deepEqual(
    seen.map((event) => ({ channel: event.channel, type: event.type, payload: event.payload })),
    [
      { channel: "saved-prompts", type: "savedPrompt.upserted", payload: created },
      { channel: "saved-prompts", type: "savedPrompt.deleted", payload: { id: created.id, projectPath: null } }
    ]
  );
});

// --- Who created it ------------------------

const AGENT = { kind: "agent" as const, threadId: "t-1", projectPath: "/w/acme/api", agent: "claude", title: "Fix auth" };

test("createdBy is derived from the principal: an agent's create is stamped, the user's and an external client's are not", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const byAgent = await service.create({ title: "A", body: "a", projectPath: null }, AGENT);
  assert.deepEqual(byAgent.createdBy, { kind: "agent", threadId: "t-1", agent: "claude", title: "Fix auth" });
  // A body field naming createdBy is ignored, whoever sends it.
  const forged = { title: "U", body: "u", projectPath: null, createdBy: { kind: "agent", threadId: "x" } };
  assert.equal("createdBy" in (await service.create(forged as never)), false, "the user's create carries none");
  assert.equal("createdBy" in (await service.create({ title: "E", body: "e", projectPath: null }, { kind: "external", credentialId: "cred_1" })), false);
  const stored = (await onDisk(s)).prompts.find((p) => p.id === byAgent.id);
  assert.deepEqual(stored?.createdBy, byAgent.createdBy, "persisted");
  // A later edit never changes it.
  const edited = await service.update(byAgent.id, { title: "A2" }, { kind: "user" });
  assert.deepEqual(edited.createdBy, byAgent.createdBy);
});

test("pinning an agent-created prompt is the user's alone: 403 AGENT_PROMPT_PIN_REFUSED for agents and external clients", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  await refuses(service.create({ title: "A", body: "a", projectPath: null, pinned: true }, AGENT), 403, "AGENT_PROMPT_PIN_REFUSED");
  assert.equal((await service.list(null)).prompts.length, 0, "nothing was created");
  const prompt = await service.create({ title: "A", body: "a", projectPath: null }, AGENT);
  await refuses(service.update(prompt.id, { pinned: true }, AGENT), 403, "AGENT_PROMPT_PIN_REFUSED");
  await refuses(service.update(prompt.id, { pinned: true, title: "x" }, { kind: "external" }), 403, "AGENT_PROMPT_PIN_REFUSED");
  assert.equal(service.get(prompt.id)?.title, "A", "a refused patch changes nothing");
  // The user pins it (the default principal is the user); anyone may unpin.
  assert.equal((await service.update(prompt.id, { pinned: true })).pinned, true);
  assert.equal((await service.update(prompt.id, { pinned: false }, AGENT)).pinned, false);
  // A user-created prompt pins from any caller.
  const mine = await service.create({ title: "U", body: "u", projectPath: null });
  assert.equal((await service.update(mine.id, { pinned: true }, { kind: "external" })).pinned, true);
});

test("createdBy tolerance: a newer kind, unknown fields and a null survive the read and every rewrite", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  await writeLibrary(s, {
    version: 1,
    prompts: [
      storedRecord({ id: "agent", createdBy: { kind: "agent", threadId: "t-9", agent: "codex", title: "T", model: "gpt" } }),
      storedRecord({ id: "newer", createdBy: { kind: "workflow", workflowId: "wf_1" } }),
      storedRecord({ id: "null", createdBy: null }),
      storedRecord({ id: "broken", createdBy: "agent" })
    ]
  });
  const service = s.service();
  await service.load();
  assert.deepEqual((await service.list(null)).prompts.map((p) => p.id), ["agent", "newer", "null"], "a non-object createdBy sets the record aside");
  assert.equal(service.get("null")!.createdBy, undefined, "null reads as absent (the user's)");
  // A newer build's kind reads as the user's: anyone may pin it.
  assert.equal((await service.update("newer", { pinned: true }, AGENT)).pinned, true);
  await refuses(service.update("agent", { pinned: true }, AGENT), 403, "AGENT_PROMPT_PIN_REFUSED");
  await service.update("agent", { title: "Renamed" });
  const disk = await onDisk(s);
  assert.deepEqual(disk.prompts.find((p) => p.id === "agent")?.createdBy, { kind: "agent", threadId: "t-9", agent: "codex", title: "T", model: "gpt" });
  assert.deepEqual(disk.prompts.find((p) => p.id === "newer")?.createdBy, { kind: "workflow", workflowId: "wf_1" });
  assert.deepEqual(disk.prompts.find((p) => p.id === "broken"), storedRecord({ id: "broken", createdBy: "agent" }), "kept verbatim");
  assert.equal("createdBy" in disk.prompts.find((p) => p.id === "null")!, false, "rewritten as absent");
});

/** A workflow whose agent block uses saved prompt `promptId`. */
function usingWorkflow(id: string, promptId: string): never {
  return { id, name: id, project: { kind: "existing", projectPath: "/w/acme/site" }, nodes: [{ id: "n", name: "Agent", type: "agent", config: { prompt: { kind: "saved", promptId } } }] } as never;
}

async function usesRoutes(t: TestContext, onGitRead: () => void = () => {}) {
  const s = await scratch();
  t.after(s.cleanup);
  await writeLibrary(s, { version: 1, prompts: [] });
  // The library's Git read is an await inside the write: a hook there lands a concurrent save mid-write.
  const service = new SavedPromptsService({
    file: s.file, workspacesDir: () => s.workspacesDir, fsRoot: () => s.workspacesDir, logger: quiet,
    git: { topLevel: async (path) => path, remoteUrl: async () => { onGitRead(); return null; } }
  });
  await service.load();
  const index = new WorkflowReferenceIndex();
  index.rebuild({ workflows: [] });
  const app = Fastify();
  registerSavedPromptRoutes(app, { service, workflowReferences: () => index });
  await app.ready();
  t.after(() => app.close());
  const prompt = await service.create({ title: "T", body: "B", projectPath: null });
  return { s, service, index, app, prompt };
}

test("expectWorkflowUses on PUT and DELETE: refused 409 WORKFLOW_USES_CHANGED, nothing saved, unless the index's uses are exactly those; without it (the UI) nothing changes", async (t) => {
  const { service, index, app, prompt } = await usesRoutes(t);
  const put = (payload: Record<string, unknown>) => app.inject({ method: "PUT", url: `/api/saved-prompts/${prompt.id}`, payload });
  index.set(usingWorkflow("wf_1", prompt.id));
  const stale = await put({ title: "Changed", expectWorkflowUses: [] });
  assert.equal(stale.statusCode, 409, stale.body);
  assert.equal(stale.json().code, "WORKFLOW_USES_CHANGED");
  assert.equal(service.get(prompt.id)?.title, "T");
  const matching = await put({ title: "Changed", expectWorkflowUses: ["wf_1"] });
  assert.equal(matching.statusCode, 200, matching.body);
  assert.equal(matching.json().title, "Changed");
  assert.equal("expectWorkflowUses" in service.get(prompt.id)!, false, "a precondition, never a stored field");
  const ui = await put({ title: "From the rail" });
  assert.equal(ui.statusCode, 200, "the UI sends none: unchanged behaviour");
  assert.equal((await put({ title: "x", expectWorkflowUses: "wf_1" })).statusCode, 400);
  // Unknown uses (a record this build cannot read mentions the prompt): refused even when the list "matches".
  index.rebuild({ workflows: [usingWorkflow("wf_1", prompt.id)], unreadable: [{ id: "wf_x", nodes: [{ config: { prompt: { promptId: prompt.id } } }] }] });
  assert.equal((await put({ title: "y", expectWorkflowUses: ["wf_1"] })).statusCode, 409);
  index.rebuild({ workflows: [usingWorkflow("wf_1", prompt.id)] });
  const del = (expect?: string) => app.inject({ method: "DELETE", url: `/api/saved-prompts/${prompt.id}${expect === undefined ? "" : `?expectWorkflowUses=${expect}`}` });
  assert.equal((await del("")).statusCode, 409);
  assert.ok(service.get(prompt.id), "not deleted");
  assert.equal((await del("wf_1")).statusCode, 204);
  assert.equal(service.get(prompt.id), undefined);
});

test("expectWorkflowUses race: a workflow saved while the write awaits is seen in the write's own step, and the write is refused", async (t) => {
  let land: (() => void) | null = null;
  const { s, service, index, app, prompt } = await usesRoutes(t, () => { land?.(); land = null; });
  const site = await s.project("acme", "site");
  // The checks before the write passed (no use); the move's own await is where the save lands.
  land = () => index.set(usingWorkflow("wf_late", prompt.id));
  const res = await app.inject({ method: "PUT", url: `/api/saved-prompts/${prompt.id}`, payload: { title: "Moved", projectPath: site, expectWorkflowUses: [] } });
  assert.equal(res.statusCode, 409, res.body);
  assert.equal(res.json().code, "WORKFLOW_USES_CHANGED");
  assert.deepEqual([service.get(prompt.id)?.title, service.get(prompt.id)?.projectPath], ["T", null], "nothing saved");
});

test("expectWorkflowUses with no workflow index: refused 409, never read as no uses; a write without it goes through", async (t) => {
  const s = await scratch();
  t.after(s.cleanup);
  const service = await emptyService(s);
  const app = Fastify();
  registerSavedPromptRoutes(app, { service });
  await app.ready();
  t.after(() => app.close());
  const prompt = await service.create({ title: "T", body: "B", projectPath: null });
  const refused = await app.inject({ method: "PUT", url: `/api/saved-prompts/${prompt.id}`, payload: { title: "x", expectWorkflowUses: [] } });
  assert.equal(refused.statusCode, 409, refused.body);
  assert.equal(refused.json().code, "WORKFLOW_USES_CHANGED");
  assert.equal((await app.inject({ method: "DELETE", url: `/api/saved-prompts/${prompt.id}?expectWorkflowUses=` })).statusCode, 409);
  assert.equal(service.get(prompt.id)?.title, "T");
  assert.equal((await app.inject({ method: "PUT", url: `/api/saved-prompts/${prompt.id}`, payload: { title: "UI" } })).statusCode, 200);
});

test("list rows carry usesUnknown when the index cannot tell which workflows use a prompt, and only then", async (t) => {
  const { index, app, prompt, service } = await usesRoutes(t);
  const other = await service.create({ title: "Other", body: "B", projectPath: null });
  index.rebuild({ workflows: [usingWorkflow("wf_1", prompt.id)], unreadable: [{ id: "wf_x", nodes: [{ config: { prompt: { promptId: prompt.id } } }] }] });
  const rows = (await app.inject({ method: "GET", url: "/api/saved-prompts" })).json().prompts as SavedPrompt[];
  const row = rows.find((entry) => entry.id === prompt.id)!;
  assert.equal(row.usesUnknown, true);
  assert.deepEqual(row.usedByWorkflows?.map((use) => use.workflowId), ["wf_1"]);
  assert.equal("usesUnknown" in rows.find((entry) => entry.id === other.id)!, false);
  assert.equal((await app.inject({ method: "GET", url: `/api/saved-prompts/${prompt.id}` })).json().usesUnknown, true);
  const omitted = (await app.inject({ method: "GET", url: "/api/saved-prompts?usedByWorkflows=omit" })).json().prompts as SavedPrompt[];
  assert.equal(omitted.some((entry) => "usesUnknown" in entry), false, "omit: the caller reads the index itself");
});
