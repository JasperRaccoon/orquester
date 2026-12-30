import assert from "node:assert/strict";
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { AccountsService } from "./accounts.ts";
import { Broadcaster } from "./broadcaster.ts";
import { GitService } from "./git.ts";
import { localServer } from "./server-testing.ts";

// Route-level coverage for the two guards that keep a scaffold flow from
// landing on top of someone's work: the non-empty-dir 409 on project create,
// and the bounds on the typed `initialCommand`; and for the visibility of a new
// repository.

// An inert session factory lets valid input pass the HTTP validation seam.
const harness = (t: test.TestContext, accounts?: object) =>
  localServer(t, { sessions: { create: async () => ({ id: "created", projectPath: "" }) }, accounts });

test("creating a project refuses an existing NON-EMPTY directory", async (t) => {
  const h = await harness(t);

  const taken = join(h.root, "acme", "taken");
  await mkdir(taken, { recursive: true });
  await writeFile(join(taken, "README.md"), "someone's work\n", "utf8");

  const res = await h.app.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "empty", name: "taken" }
  });
  assert.equal(res.statusCode, 409);
  assert.equal(res.json().code, "DIRECTORY_NOT_EMPTY");
  // The guard must not have touched the directory it refused.
  assert.deepEqual(await readdir(taken), ["README.md"]);
});

test("creating a project still succeeds on a fresh or existing EMPTY directory", async (t) => {
  const h = await harness(t);

  const fresh = await h.app.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { name: "fresh" }
  });
  assert.equal(fresh.statusCode, 200);
  assert.equal(fresh.json().path, join(h.root, "acme", "fresh"));

  // Re-creating over the empty shell it just made is the legit case (an
  // abandoned project dir), and must not regress into a 409.
  const again = await h.app.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "empty", name: "fresh" }
  });
  assert.equal(again.statusCode, 200);
});

test("a workspace or project that changes is announced to every client; a refused change is not", async (t) => {
  const events: string[] = [];
  let heard = () => {};
  const broadcaster = new Broadcaster();
  broadcaster.add({
    send: (data) => {
      const { channel, type, payload } = JSON.parse(data);
      events.push(`${channel} ${type} ${payload.workspace}`);
      heard();
    }
  });
  const h = await localServer(t, { broadcaster });
  const announced = async (method: "POST" | "PUT", url: string, payload: object) => {
    const event = new Promise<void>((resolve) => (heard = resolve));
    assert.equal((await h.app.inject({ method, url, payload })).statusCode, 200);
    await event;
  };
  await announced("POST", "/api/workspaces", { name: "acme" });
  assert.equal((await h.app.inject({ method: "POST", url: "/api/workspaces/acme/projects", payload: { name: ".." } })).statusCode, 400);
  for (const method of ["GET", "HEAD"] as const) await h.app.inject({ method, url: "/api/workspaces" });
  await announced("POST", "/api/workspaces/acme/projects", { name: "shop" });
  await announced("PUT", "/api/workspaces/acme/projects/shop", { isArchived: true });
  assert.deepEqual(events, Array(3).fill("projects workspaces.changed acme"));
});

test("a project name that is an existing FILE is refused, not a 500", async (t) => {
  const h = await harness(t);

  await mkdir(join(h.root, "acme"), { recursive: true });
  await writeFile(join(h.root, "acme", "notes"), "x", "utf8");

  const res = await h.app.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "empty", name: "notes" }
  });
  assert.equal(res.statusCode, 409);
  assert.equal(res.json().code, "DIRECTORY_NOT_EMPTY");
});

test("a new repository is public only when the request says so", async (t) => {
  const asked: string[] = [];
  const h = await harness(t, {
    createRepo: async (_accountId: string, repo: { visibility: string }) => {
      asked.push(repo.visibility);
      throw new Error("no more repositories");
    }
  });
  await writeFile(join(h.root, "workspaces.json"), JSON.stringify({ workspaces: [{ name: "acme", createdAt: "", gitAccountId: "acc-1" }] }), "utf8");

  for (const visibility of ["public", "private", "internal", undefined]) {
    const res = await h.app.inject({
      method: "POST",
      url: "/api/workspaces/acme/projects",
      payload: { source: "create", owner: "octo", name: "site", visibility }
    });
    assert.equal(res.json().message, "no more repositories");
  }
  assert.deepEqual(asked, ["public", "private", "private", "private"]);
});

test("initialCommand is rejected when it is over-long or carries control bytes", async (t) => {
  const h = await harness(t);

  const create = async (initialCommand: string) =>
    h.app.inject({
      method: "POST",
      url: "/api/sessions",
      payload: { kind: "shell", refId: "sh", initialCommand }
    });

  const bad = [
    "a".repeat(4097),
    "echo hi\nrm -rf /",
    // An OSC title sequence: legitimate in a raw keystroke stream, never in a
    // launch command a client asks the daemon to type on its behalf.
    "echo \u001b]0;pwned\u0007",
    "echo hi\r"
  ];
  for (const command of bad) {
    const res = await create(command);
    assert.equal(res.statusCode, 400, JSON.stringify(command.slice(0, 20)));
    assert.equal(res.json().code, "INVALID_INITIAL_COMMAND");
  }

  // A valid request succeeds, so a blanket refusal cannot satisfy this test.
  const ok = await create("npm create vite@latest . -- --template react-ts");
  assert.equal(ok.statusCode, 200, ok.body);
});

test("a terminal launch naming an Agent Profile is refused, never silently Global", async (t) => {
  const h = await harness(t);

  for (const kind of ["shell", "agent"]) {
    const res = await h.app.inject({ method: "POST", url: "/api/sessions", payload: { kind, refId: "sh", profileId: "prof-1" } });
    assert.equal(res.statusCode, 400, kind);
    assert.equal(res.json().code, "INVALID_PROFILE");
    assert.match(res.json().message, /agent-chat/);
  }
  // Absent or null: a plain terminal launch.
  for (const payload of [{ kind: "shell", refId: "sh" }, { kind: "shell", refId: "sh", profileId: null }]) {
    const res = await h.app.inject({ method: "POST", url: "/api/sessions", payload });
    assert.equal(res.statusCode, 200, JSON.stringify(payload));
  }
});

test("a launch and a resize leave out what is no text or no number, and take whole cells", async (t) => {
  const seen: unknown[] = [];
  const h = await localServer(t, {
    sessions: {
      create: async ({ kind, refId, title, cwd, cols, rows }: Record<string, unknown>) => {
        seen.push({ kind, refId, title, cwd, cols, rows });
        return { id: "s", projectPath: "" };
      },
      resize: (_id: string, cols: unknown, rows: unknown) => seen.push([cols, rows])
    }
  });

  const res = await h.app.inject({ method: "POST", url: "/api/sessions", payload: { kind: "shell", refId: "sh", title: 42, cwd: "/w", cols: 80.5, rows: "24" } });
  assert.equal(res.statusCode, 200, res.body);
  for (const payload of [{ cols: 100.9, rows: 30 }, { cols: "100", rows: null }, {}]) {
    assert.equal((await h.app.inject({ method: "POST", url: "/api/sessions/s/resize", payload })).statusCode, 204);
  }
  assert.deepEqual(seen, [{ kind: "shell", refId: "sh", title: undefined, cwd: "/w", cols: 80, rows: 0 }, [100, 30], [0, 0], [0, 0]]);
});

test("a workspace is not bound to a git account that is no text", async (t) => {
  const h = await harness(t);

  const res = await h.app.inject({ method: "POST", url: "/api/workspaces", payload: { name: "acme", gitAccountId: 42 } });
  assert.equal(res.statusCode, 200, res.body);
  assert.equal(res.json().gitAccountId, null);
  const [entry] = JSON.parse(await readFile(join(h.root, "workspaces.json"), "utf8")).workspaces;
  assert.equal(entry.name, "acme");
  assert.equal("gitAccountId" in entry, false);
});

test("a git account is added from the fields that are text", async (t) => {
  const added: unknown[] = [];
  const h = await harness(t, { add: async (account: unknown) => (added.push(account), {}) });

  const res = await h.app.inject({ method: "POST", url: "/api/accounts", payload: { provider: "github", label: 5, token: "t" } });
  assert.equal(res.statusCode, 200, res.body);
  assert.deepEqual(added, [{ provider: "github", token: "t" }]);
});

test("an expiry that is no text is not stored with a git account's token", async (t) => {
  const saved: unknown[] = [];
  const h = await harness(t, { setToken: async (...given: unknown[]) => void saved.push(given) });

  for (const tokenExpiresAt of [42, "2030-01-01"]) {
    const res = await h.app.inject({ method: "POST", url: "/api/accounts/a/token", payload: { token: "t", tokenExpiresAt } });
    assert.equal(res.statusCode, 204, res.body);
  }
  assert.deepEqual(saved, [["a", "t", undefined], ["a", "t", "2030-01-01"]]);
});

test("a stash action whose sha is no text or whose index is no position is a 400", async (t) => {
  const h = await localServer(t, { git: new GitService() });

  for (const [given, message] of [
    [{ index: 0, sha: 5 }, "path, index and sha required."],
    [{ index: 0, sha: ["a"] }, "path, index and sha required."],
    [{ index: 1e300, sha: "a" }, "A stash index is required."]
  ] as const) {
    const res = await h.app.inject({ method: "POST", url: "/api/git/stash/drop", payload: { path: h.root, ...given } });
    assert.deepEqual([res.statusCode, res.json().message], [400, message]);
  }
});

test("a field of the wrong type is a 400 that names it", async (t) => {
  const asked: string[][] = [];
  const h = await localServer(t, {
    git: new GitService({ runner: async (_file, args) => (asked.push(args), { stdout: "", stderr: "" }) }),
    sessions: { rename: () => undefined, reorder: () => undefined },
    accounts: { setToken: async () => undefined }
  });

  for (const [url, given, message] of [
    ["/api/sessions/reorder", {}, "ids must be a list of strings."],
    ["/api/sessions/reorder", { ids: "s1" }, "ids must be a list of strings."],
    ["/api/accounts/a/token", { token: 5 }, "token must be a string."],
    ["/api/git/checkout", { path: ["a"] }, "path must be a string."],
    ["/api/git/checkout", { branch: 5 }, "branch must be a string."],
    ["/api/git/commit", { summary: "s", description: 5 }, "description must be a string."],
    ["/api/git/stash", { message: 5 }, "message must be a string."],
    ["/api/git/stage", { files: 5 }, "files must be a list of strings."],
    ["/api/git/discard", { files: [null] }, "files must be a list of strings."]
  ] as const) {
    const res = await h.app.inject({ method: "POST", url, payload: { path: h.root, ...given } });
    assert.deepEqual([res.statusCode, res.json()], [400, { code: "INVALID_REQUEST", message }], url);
  }
  const renamed = await h.app.inject({ method: "PUT", url: "/api/sessions/s1", payload: { title: 5 } });
  assert.deepEqual([renamed.statusCode, renamed.json().message], [400, "title must be a string."]);
  // A parameter given several times is a list.
  for (const [query, name] of [["status?path=", "path"], ["commit?sha=a&sha=b", "sha"], ["diff?file=a&file=b", "file"]]) {
    const res = await h.app.inject({ url: `/api/git/${query}&path=${encodeURIComponent(h.root)}` });
    assert.deepEqual([res.statusCode, res.json().message], [400, `${name} must be a string.`]);
  }
  assert.deepEqual(asked, []);
});

test("an unknown git provider is a 400 that names it", async (t) => {
  const h = await harness(t, new AccountsService("/nonexistent/accounts.json", "/nonexistent/keys"));

  for (const provider of ["gitlab", "constructor"]) {
    const res = await h.app.inject({ method: "POST", url: "/api/accounts", payload: { provider, label: "l", token: "t" } });
    assert.deepEqual([res.statusCode, res.json()], [400, { code: "ACCOUNT_ERROR", message: `Unknown git provider: ${provider}` }]);
  }
});

test("a to-do list or a file asked for with several names is refused", async (t) => {
  const h = await localServer(t, { todos: { list: () => [] } });

  for (const url of ["/api/todos?scope=project&refKey=a&refKey=b", "/api/fs/read?path=a&path=b"]) {
    assert.equal((await h.app.inject({ url })).statusCode, 400, url);
  }
});
