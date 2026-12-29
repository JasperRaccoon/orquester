import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setImmediate } from "node:timers/promises";
import type { RegistryEntry } from "@orquester/api";
import type { ActivityCause } from "./ansi-activity.ts";
import type { RegistryService } from "./registry.ts";
import { drainSessionIndexWrites, LocalSessionManager, SessionError, SessionManager } from "./sessions.ts";
import type { Tmux } from "./tmux.ts";

function shRegistry(args: string[]): RegistryService {
  const sh: RegistryEntry = {
    id: "sh",
    name: "sh",
    kind: "shell",
    bin: ["/bin/sh"],
    args,
    enabled: true,
    resolvedBin: "/bin/sh",
    installState: "idle",
  };
  return { get: (id: string) => (id === sh.id ? sh : undefined) } as Pick<RegistryService, "get"> as RegistryService;
}

/** A tmux whose attach client prints a version and exits, and whose `hasSession` answers when `alive` does. */
function fakeTmux(alive: Promise<boolean>, asked: () => void = () => {}): Tmux {
  return {
    newSession: async () => undefined,
    attachArgs: () => ["-V"],
    hasSession: () => {
      asked();
      return alive;
    },
    killSession: async () => undefined,
  } as Partial<Tmux> as Tmux;
}

test("LocalSessionManager raises finished attention when the command exits", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-exit-"));
  const mgr = new LocalSessionManager(shRegistry(["-c", "printf 'bye\\n'; exit 3"]));
  const order: string[] = [];

  mgr.lifecycle.on("exited", () => order.push("exited"));
  mgr.lifecycle.on("activity", (e: { cause: ActivityCause }) => order.push(`activity:${e.cause}`));

  try {
    const exited = once(mgr.lifecycle, "exited", { signal: AbortSignal.timeout(10_000) });
    const session = await mgr.create({ kind: "shell", refId: "sh", projectPath: root, cwd: root });
    await exited;
    const activity = mgr.activity(session.id)!;
    assert.equal(activity.state, "idle");
    assert.equal(typeof activity.needsAttentionAt, "string");
    assert.equal(mgr.get(session.id)?.status, "exited");
    // The stamp has to land AFTER the "exited" broadcast: that summary carries
    // no activity, so a client resetting on exit would otherwise drop it.
    assert.ok(
      order.indexOf("exited") < order.indexOf("activity:exit"),
      `expected exit attention after the exited event, got ${order.join(",")}`
    );
  } finally {
    mgr.closeAll();
    await rm(root, { recursive: true, force: true });
  }
});

test("a create that cannot write its launch script leaves no session behind", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-script-"));
  const mgr = new SessionManager(shRegistry([]), fakeTmux(Promise.resolve(false)), join(root, "sessions.json"), {
    resolveExtraEnv: () => ({ env: { TOKEN_DIR: "/x" }, accountId: "account" }),
  });
  const savedTmpdir = process.env.TMPDIR;
  process.env.TMPDIR = join(root, "missing");
  try {
    await assert.rejects(mgr.create({ kind: "shell", refId: "sh", projectPath: root, cwd: root }), SessionError);
    assert.deepEqual(mgr.list(), []);
    assert.deepEqual([...mgr.liveAccountIds()], []);
  } finally {
    if (savedTmpdir === undefined) delete process.env.TMPDIR;
    else process.env.TMPDIR = savedTmpdir;
    mgr.closeAll();
    await rm(root, { recursive: true, force: true });
  }
});

test("a tab closed while its exit is being checked emits no exited after closed", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-closing-"));
  let answer!: (alive: boolean) => void;
  let asked!: () => void;
  const alive = new Promise<boolean>((resolve) => (answer = resolve));
  const checking = new Promise<void>((resolve) => (asked = resolve));
  const mgr = new SessionManager(shRegistry([]), fakeTmux(alive, asked), join(root, "sessions.json"));
  const events: string[] = [];
  mgr.lifecycle.on("closed", () => events.push("closed"));
  mgr.lifecycle.on("exited", () => events.push("exited"));
  try {
    const session = await mgr.create({ kind: "shell", refId: "sh", projectPath: root, cwd: root });
    await checking;
    mgr.close(session.id);
    answer(false);
    await setImmediate();
    assert.deepEqual(events, ["closed"]);
  } finally {
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});
