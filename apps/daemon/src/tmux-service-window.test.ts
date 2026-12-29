import { test } from "node:test";
import assert from "node:assert/strict";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeTestTmux } from "./tmux.testing.ts";
import { Tmux } from "./tmux.ts";

// The desktop helpers: listServiceSessions, newServiceWindow,
// listServiceWindows — against a throwaway `-S` server, never the daemon's.

test("service windows: named first window, extra windows, pane pids", async (t) => {
  const tmux = await makeTestTmux(t, "orq-tmux-win-");
  if (!tmux) return t.skip("no tmux");
  await tmux.newServiceSession({
    name: "orqsvc-desktop-a",
    windowName: "host",
    cwd: "/tmp",
    env: {},
    bin: "sleep",
    args: ["60"]
  });
  await tmux.newServiceWindow({
    session: "orqsvc-desktop-a",
    name: "app-one two",
    cwd: "/tmp",
    env: {},
    bin: "sleep",
    args: ["60"]
  });
  await tmux.newServiceSession({ name: "orqsvc-other", cwd: "/tmp", env: {}, bin: "sleep", args: ["60"] });

  const windows = await tmux.listServiceWindows("orqsvc-desktop-a");
  assert.deepEqual(
    windows.map((w) => w.name),
    ["host", "app-one two"]
  );
  for (const w of windows) {
    assert.ok(Number.isInteger(w.panePid) && w.panePid > 1);
  }
  assert.deepEqual(await tmux.listServiceSessions("orqsvc-desktop-"), ["orqsvc-desktop-a"]);
  assert.deepEqual(await tmux.listServiceWindows("orqsvc-desktop-missing"), []);
});

test("service window helpers keep the orqsvc- guard", async () => {
  const tmux = new Tmux(join(tmpdir(), "orquester-guard-must-not-be-created", "tmux.sock"));
  await assert.rejects(() => tmux.listServiceSessions("orq-"), /orqsvc-/);
  await assert.rejects(() => tmux.listServiceWindows("orq-abc"), /orqsvc-/);
  await assert.rejects(() =>
    tmux.newServiceWindow({ session: "orq-abc", name: "x", cwd: "/tmp", env: {}, bin: "sleep", args: ["1"] }),
    /orqsvc-/
  );
});

test("listServiceSessions is empty when no server runs", async (t) => {
  const tmux = await makeTestTmux(t, "orq-tmux-win-");
  if (!tmux) return t.skip("no tmux");
  assert.deepEqual(await tmux.listServiceSessions("orqsvc-desktop-"), []);
});
