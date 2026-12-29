/**
 * `DELETE /api/agent-accounts/:id` refuses while a session still runs under
 * the account: that session would re-create the deleted home as an orphan.
 * The Claude sign-in's code route maps the link's verdicts to statuses.
 */

import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { test } from "node:test";

import { testServer } from "./server-testing.ts";

async function accountsRoute(live: Set<string>, removed: string[], extra: Record<string, unknown> = {}, unclaimed = new Set<string>()) {
  const appdir = await mkdtemp(join(tmpdir(), "orq-accounts-route-"));
  const app = testServer(
    appdir,
    {
      sessions: {
        liveAccountIds: () => live,
        unclaimedAccountIds: () => unclaimed,
        // The one terminal that ran under it has ended since the last look.
        releaseEndedPanes: async () => void unclaimed.delete("acc-ended"),
        list: () => [
          { id: "s1", title: "Fix the build", accountId: "acc-busy" },
          { id: "s2", title: "Other", accountId: "acc-other" }
        ]
      },
      agentAccounts: {
        removeAccount: async (id: string) => {
          removed.push(id);
        }
      },
      ...extra
    },
    "local"
  );
  return { app, cleanup: () => rm(appdir, { recursive: true, force: true }) };
}

test("an account a live session runs under is not deleted, and the tab is named", async () => {
  const removed: string[] = [];
  const { app, cleanup } = await accountsRoute(new Set(["acc-busy"]), removed);
  try {
    const refused = await app.inject({ method: "DELETE", url: "/api/agent-accounts/acc-busy" });
    assert.equal(refused.statusCode, 409);
    assert.match(refused.json().error, /"Fix the build"/);
    assert.deepEqual(removed, []);

    const ok = await app.inject({ method: "DELETE", url: "/api/agent-accounts/acc-idle" });
    assert.equal(ok.statusCode, 200);
    assert.deepEqual(removed, ["acc-idle"]);
  } finally {
    await app.close();
    await cleanup();
  }
});

test("an account a terminal without its tab may run under is not deleted until that terminal ends", async () => {
  const removed: string[] = [];
  const { app, cleanup } = await accountsRoute(new Set(), removed, {}, new Set(["acc-held", "acc-ended"]));
  try {
    const refused = await app.inject({ method: "DELETE", url: "/api/agent-accounts/acc-held" });
    assert.equal(refused.statusCode, 409);
    assert.match(refused.json().error, /lost its tab/);
    assert.deepEqual(removed, []);

    const ended = await app.inject({ method: "DELETE", url: "/api/agent-accounts/acc-ended" });
    assert.equal(ended.statusCode, 200);
    assert.deepEqual(removed, ["acc-ended"]);
  } finally {
    await app.close();
    await cleanup();
  }
});

test("the host's own grok login is imported whatever else the request carries", async () => {
  const imported: { from: string; label?: string }[] = [];
  const importAccount = async (input: { from: string; label?: string }) => (imported.push(input), { id: "acc-grok" });
  const { app, cleanup } = await accountsRoute(new Set(), [], { agentAccounts: { importAccount } });
  try {
    const res = await app.inject({ method: "POST", url: "/api/agent-accounts", payload: { fromSystem: "grok", from: 5, label: 5 } });
    assert.equal(res.statusCode, 200, res.body);
    assert.equal(imported.length, 1);
    assert.equal(basename(imported[0]!.from), "auth.json");
    assert.equal(imported[0]!.label, undefined);
  } finally {
    await app.close();
    await cleanup();
  }
});

test("an import or a default account of the wrong type is a 400 that says so", async () => {
  const { app, cleanup } = await accountsRoute(new Set(), [], { agentAccounts: {} });
  try {
    for (const name of ["from", "content", "label"]) {
      const res = await app.inject({ method: "POST", url: "/api/agent-accounts", payload: { content: "{}", [name]: 5 } });
      assert.deepEqual([res.statusCode, res.json()], [400, { error: `${name} must be a string.` }]);
    }
    const res = await app.inject({ method: "PUT", url: "/api/agent-accounts/defaults", headers: { "content-type": "application/json" }, payload: "5" });
    assert.deepEqual([res.statusCode, res.json()], [400, { error: "The body must be an object." }]);
  } finally {
    await app.close();
    await cleanup();
  }
});

test("the Claude sign-in code route answers the account, or the link's refusal as a status", async () => {
  const submitted: string[] = [];
  const verdicts = [
    { ok: true, account: { id: "acc-new", agent: "claude" } },
    { ok: false, code: "invalid", error: "That code was not accepted" },
    { ok: false, code: "idle", error: "No Claude sign-in is in progress" },
    { ok: false, code: "upstream", error: "Claude token exchange failed" }
  ];
  const { app, cleanup } = await accountsRoute(new Set(), [], {
    claudeOAuthLink: {
      submit: async (code: string) => {
        submitted.push(code);
        return verdicts.shift();
      }
    }
  });
  try {
    const post = (payload: unknown) =>
      app.inject({ method: "POST", url: "/api/agent-accounts/claude/link/code", payload: payload as object });
    const empty = await post({ code: "  " });
    assert.equal(empty.statusCode, 400);
    assert.deepEqual(submitted, [], "an empty paste never reaches the link");

    const ok = await post({ code: "abc#state" });
    assert.equal(ok.statusCode, 200);
    assert.equal(ok.json().id, "acc-new");
    assert.equal((await post({ code: "abc#state" })).statusCode, 400);
    assert.equal((await post({ code: "abc#state" })).statusCode, 409);
    const upstream = await post({ code: "abc#state" });
    assert.equal(upstream.statusCode, 502);
    assert.match(upstream.json().error, /token exchange failed/);
  } finally {
    await app.close();
    await cleanup();
  }
});
