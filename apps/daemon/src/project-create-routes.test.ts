import assert from "node:assert/strict";
import { createWriteStream } from "node:fs";
import { mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { createDefaultClientConfig, createDefaultDaemonConfig } from "@orquester/config";
import { createServer } from "./index.js";

// Route-level coverage for the two guards that keep a scaffold flow from
// landing on top of someone's work: the non-empty-dir 409 on project create,
// and the bounds on the typed `initialCommand`; and for the visibility of a new
// repository. Built with the same
// inject-only harness as devtools-routes.test.ts — nothing listens.

type CreateServerArgs = Parameters<typeof createServer>;

async function harness(accounts?: object): Promise<{
  root: string;
  workspacesDir: string;
  inject: ReturnType<typeof createServer>["inject"];
  close: () => Promise<void>;
}> {
  const root = await mkdtemp(join(tmpdir(), "orquester-project-create-"));
  const workspacesDir = join(root, "workspaces");
  await mkdir(workspacesDir, { recursive: true });

  const resolved = {
    daemonDir: join(root, "daemon"),
    workspacesDir,
    workspacesMetaFile: join(root, "daemon", "workspaces.json"),
    fsRoot: workspacesDir
  } as unknown as CreateServerArgs[1];

  // An inert session factory lets valid input pass the HTTP validation seam.
  const services = {
    sessions: { create: async () => ({ id: "created", projectPath: "" }) },
    accounts
  } as unknown as CreateServerArgs[4];

  const app = createServer(
    createDefaultDaemonConfig({ env: {} }),
    resolved,
    createDefaultClientConfig(join(root, "daemon.sock")),
    createWriteStream("/dev/null"),
    services,
    { authRequired: false, mode: "local" }
  );
  return {
    root,
    workspacesDir,
    inject: app.inject.bind(app),
    close: async () => {
      await app.close();
      await rm(root, { recursive: true, force: true });
    }
  };
}

test("creating a project refuses an existing NON-EMPTY directory", async (t) => {
  const h = await harness();
  t.after(() => h.close());

  const taken = join(h.workspacesDir, "acme", "taken");
  await mkdir(taken, { recursive: true });
  await writeFile(join(taken, "README.md"), "someone's work\n", "utf8");

  const res = await h.inject({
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
  const h = await harness();
  t.after(() => h.close());

  const fresh = await h.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { name: "fresh" }
  });
  assert.equal(fresh.statusCode, 200);
  assert.equal(fresh.json().path, join(h.workspacesDir, "acme", "fresh"));

  // Re-creating over the empty shell it just made is the legit case (an
  // abandoned project dir), and must not regress into a 409.
  const again = await h.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "empty", name: "fresh" }
  });
  assert.equal(again.statusCode, 200);
});

test("a project name that is an existing FILE is refused, not a 500", async (t) => {
  const h = await harness();
  t.after(() => h.close());

  await mkdir(join(h.workspacesDir, "acme"), { recursive: true });
  await writeFile(join(h.workspacesDir, "acme", "notes"), "x", "utf8");

  const res = await h.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "empty", name: "notes" }
  });
  assert.equal(res.statusCode, 409);
  assert.equal(res.json().code, "DIRECTORY_NOT_EMPTY");
});

test("a new repository is public only when the request says so", async (t) => {
  const asked: string[] = [];
  const h = await harness({
    createRepo: async (_accountId: string, repo: { visibility: string }) => {
      asked.push(repo.visibility);
      throw new Error("no more repositories");
    }
  });
  t.after(() => h.close());
  await mkdir(join(h.root, "daemon"), { recursive: true });
  await writeFile(join(h.root, "daemon", "workspaces.json"), JSON.stringify({ workspaces: [{ name: "acme", createdAt: "", gitAccountId: "acc-1" }] }), "utf8");

  for (const visibility of ["public", "private", "internal", undefined]) {
    const res = await h.inject({
      method: "POST",
      url: "/api/workspaces/acme/projects",
      payload: { source: "create", owner: "octo", name: "site", visibility }
    });
    assert.equal(res.json().message, "no more repositories");
  }
  assert.deepEqual(asked, ["public", "private", "private", "private"]);
});

test("initialCommand is rejected when it is over-long or carries control bytes", async (t) => {
  const h = await harness();
  t.after(() => h.close());

  const create = async (initialCommand: string) =>
    h.inject({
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
  const h = await harness();
  t.after(() => h.close());

  for (const kind of ["shell", "agent"]) {
    const res = await h.inject({ method: "POST", url: "/api/sessions", payload: { kind, refId: "sh", profileId: "prof-1" } });
    assert.equal(res.statusCode, 400, kind);
    assert.equal(res.json().code, "INVALID_PROFILE");
    assert.match(res.json().message, /agent-chat/);
  }
  // Absent or null: a plain terminal launch.
  for (const payload of [{ kind: "shell", refId: "sh" }, { kind: "shell", refId: "sh", profileId: null }]) {
    const res = await h.inject({ method: "POST", url: "/api/sessions", payload });
    assert.equal(res.statusCode, 200, JSON.stringify(payload));
  }
});
