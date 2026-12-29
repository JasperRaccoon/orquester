// `POST /api/workspaces/:ws/projects {source:"clone", ref}` — the optional clone ref
// is validated at the route (400 INVALID_REF) and handed to AccountsService.cloneFromInput.
// Nothing clones.

import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { localServer } from "./server-testing.ts";

async function harness(t: test.TestContext) {
  const refs: unknown[] = [];
  const services = {
    accounts: {
      cloneFromInput: async (...args: unknown[]) => {
        refs.push((args[4] as { ref?: string } | undefined)?.ref);
        return { name: (args[2] as string | undefined) ?? "repo" };
      }
    }
  };

  const { root, app } = await localServer(t, services);
  await writeFile(
    join(root, "workspaces.json"),
    JSON.stringify({
      version: 1,
      workspaces: [
        { name: "acme", createdAt: "2026-01-01T00:00:00.000Z", isArchived: false, archivedProjects: [], gitAccountId: "acc-1" }
      ]
    }),
    "utf8"
  );
  return { app, refs };
}

test("a bad ref is a 400 INVALID_REF and nothing is cloned", async (t) => {
  const h = await harness(t);
  for (const ref of ["-b", "--upload-pack=x", "has space", "line\nbreak", "x".repeat(251), "", 7]) {
    const res = await h.app.inject({
      method: "POST",
      url: "/api/workspaces/acme/projects",
      payload: { source: "clone", url: "git@github.com:o/r.git", ref }
    });
    assert.equal(res.statusCode, 400, JSON.stringify(ref));
    assert.equal(res.json().code, "INVALID_REF");
  }
  assert.deepEqual(h.refs, []);
  const valid = await h.app.inject({
    method: "POST",
    url: "/api/workspaces/acme/projects",
    payload: { source: "clone", url: "git@github.com:o/r.git", ref: "main" }
  });
  assert.equal(valid.statusCode, 200, valid.body);
  assert.deepEqual(h.refs, ["main"]);
});
