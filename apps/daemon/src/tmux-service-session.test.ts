import { test } from "node:test";
import assert from "node:assert/strict";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeTestTmux } from "./tmux.testing.ts";
import { Tmux } from "./tmux.ts";

test("service session lives outside orq- namespace and survives listSessions/reattach scans", async (t) => {
  const tmux = await makeTestTmux(t, "orq-tmux-svc-");
  if (!tmux) return t.skip("no tmux");
  await tmux.newServiceSession({ name: "orqsvc-test", cwd: "/tmp", env: {}, bin: "sleep", args: ["60"] });
  assert.equal(await tmux.hasServiceSession("orqsvc-test"), true);
  const sessions = await tmux.listSessions();
  assert.ok(
    !sessions.includes("svc-test") && !sessions.some((s) => s.includes("orqsvc")),
    "listSessions (the reaper's input) must not see the service session"
  );
  // Another session keeps the server up, so the answer is tmux's "can't find session" — a
  // session that is gone, not a tmux that failed (which throws).
  await tmux.newServiceSession({ name: "orqsvc-keep", cwd: "/tmp", env: {}, bin: "sleep", args: ["60"] });
  await tmux.killServiceSession("orqsvc-test");
  assert.equal(await tmux.hasServiceSession("orqsvc-test"), false);
  await tmux.killServiceSession("orqsvc-keep");
  assert.equal(await tmux.hasServiceSession("orqsvc-keep"), false, "…and no server at all is no session");
});

test("newServiceSession rejects non-orqsvc names", async () => {
  const tmux = new Tmux(join(tmpdir(), "orquester-guard-must-not-be-created", "tmux.sock"));
  await assert.rejects(() =>
    tmux.newServiceSession({ name: "orq-evil", cwd: "/tmp", env: {}, bin: "sleep", args: ["1"] }),
    /orqsvc-/
  );
  await assert.rejects(() =>
    tmux.newServiceSession({ name: "random", cwd: "/tmp", env: {}, bin: "sleep", args: ["1"] }),
    /orqsvc-/
  );
});
