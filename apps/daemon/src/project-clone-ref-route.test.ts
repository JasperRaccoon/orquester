// `POST /api/workspaces/:ws/projects {source:"clone", ref}` — the optional clone ref
// is validated at the route (400 INVALID_REF) and handed to AccountsService.cloneFromInput.
// Inject-only harness (project-create-routes.test.ts's): nothing listens, nothing clones.

import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { testServer } from "./server-testing.ts";

async function harness() {
  const workspacesDir = await mkdtemp(join(tmpdir(), "orquester-clone-ref-"));
  await writeFile(
    join(workspacesDir, "workspaces.json"),
    JSON.stringify({
      version: 1,
      workspaces: [
        { name: "acme", createdAt: "2026-01-01T00:00:00.000Z", isArchived: false, archivedProjects: [], gitAccountId: "acc-1" }
      ]
    }),
    "utf8"
  );

  const refs: unknown[] = [];
  const services = {
    accounts: {
      cloneFromInput: async (...args: unknown[]) => {
        refs.push((args[4] as { ref?: string } | undefined)?.ref);
        return { name: (args[2] as string | undefined) ?? "repo" };
      }
    }
  };

  const app = testServer(workspacesDir, services, "local");
  return {
    workspacesDir,
    refs,
    inject: app.inject.bind(app),
    close: async () => {
      await app.close();
      await rm(workspacesDir, { recursive: true, force: true });
    }
  };
}

test("a bad ref is a 400 INVALID_REF and nothing is cloned", async (t) => {
  const h = await harness();
  t.after(() => h.close());
  for (const ref of ["-b", "--upload-pack=x", "has space", "line\nbreak", "x".repeat(251), "", 7]) {
    const res = await h.inject({
      method: "POST",
      url: "/api/workspaces/acme/projects",
      payload: { source: "clone", url: "git@github.com:o/r.git", ref }
    });
    assert.equal(res.statusCode, 400, JSON.stringify(ref));
    assert.equal(res.json().code, "INVALID_REF");
  }
  assert.deepEqual(h.refs, []);
  const valid = await h.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "clone", url: "git@github.com:o/r.git", ref: "main" }
  });
  assert.equal(valid.statusCode, 200, valid.body);
  assert.deepEqual(h.refs, ["main"]);
});
