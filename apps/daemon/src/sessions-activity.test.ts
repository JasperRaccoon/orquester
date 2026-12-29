import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setImmediate } from "node:timers/promises";
import { SYSTEM_ACCOUNT_ID, type RegistryEntry } from "@orquester/api";
import type { ActivityCause } from "./ansi-activity.ts";
import type { RegistryService } from "./registry.ts";
import { drainSessionIndexWrites, LocalSessionManager, SessionError, SessionManager } from "./sessions.ts";
import type { Tmux } from "./tmux.ts";
import { makeTestTmux } from "./tmux.testing.ts";

function shRegistry(args: string[], kind: RegistryEntry["kind"] = "shell"): RegistryService {
  const sh: RegistryEntry = {
    id: "sh",
    name: "sh",
    kind,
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

test("an agent whose requested account did not resolve is refused on both backends", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-account-"));
  const launched: string[] = [];
  const options = {
    // What the accounts service answers for an account that is gone or of another agent: the System login.
    resolveExtraEnv: () => null,
    onAgentLaunch: () => void launched.push("launched"),
  };
  const tmuxBacked = new SessionManager(shRegistry([], "agent"), fakeTmux(Promise.resolve(true)), join(root, "sessions.json"), options);
  const direct = new LocalSessionManager(shRegistry([], "agent"), options);
  const request = { kind: "agent", refId: "sh", projectPath: root, cwd: root } as const;
  try {
    for (const mgr of [tmuxBacked, direct]) {
      await assert.rejects(mgr.create({ ...request, accountId: "gone" }), new SessionError('That account cannot run "sh".'));
      assert.deepEqual(mgr.list(), []);
      assert.deepEqual(launched.splice(0), []);
      const system = await mgr.create({ ...request, accountId: SYSTEM_ACCOUNT_ID });
      assert.equal(system.accountId, undefined);
      assert.deepEqual(launched.splice(0), ["launched"]);
    }
  } finally {
    tmuxBacked.closeAll();
    direct.closeAll();
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: a tab whose attach PTY cannot be spawned on boot keeps its record, and the next resize attaches it", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-attach-"));
  const indexPath = join(root, "sessions.json");
  const record = (id: string, order: number) => ({
    id, title: id, order, projectPath: root, refId: "sh", kind: "shell", cwd: root, createdAt: "2026-09-21T00:00:00.000Z", cols: 80, rows: 24
  });
  await writeFile(indexPath, JSON.stringify({ version: 1, sessions: [record("one", 0), record("two", 1)] }), "utf8");
  let outOfPtys = true;
  const attached: string[] = [];
  const tmux = {
    ...fakeTmux(Promise.resolve(true)),
    listSessions: async () => ["one", "two"],
    windowSizes: async () => new Map(),
    setWindowSizeLatest: async () => undefined,
    scrubGlobalSecrets: async () => undefined,
    attachArgs: (id: string) => {
      if (id === "one" && outOfPtys) throw new Error("forkpty(3) failed.");
      attached.push(id);
      return ["-V"];
    },
  } as Partial<Tmux> as Tmux;
  const mgr = new SessionManager(shRegistry([]), tmux, indexPath);
  const logged = t.mock.method(console, "error", () => {});
  try {
    await mgr.reattach();
    assert.equal(logged.mock.callCount(), 1);
    assert.deepEqual(mgr.list().map((s) => [s.id, s.status]), [["one", "running"], ["two", "running"]]);
    assert.deepEqual(attached, ["two"]);
    const written = JSON.parse(await readFile(indexPath, "utf8")) as { sessions: Array<{ id: string }> };
    assert.deepEqual(written.sessions.map((s) => s.id), ["one", "two"]);

    outOfPtys = false;
    mgr.resize("one", 80, 24);
    assert.deepEqual(attached, ["two", "one"]);
  } finally {
    mgr.closeAll();
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: a boot where tmux cannot list its sessions keeps every tab and unclaimed pane", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-unlisted-"));
  const indexPath = join(root, "sessions.json");
  const record = { id: "one", title: "one", order: 0, projectPath: root, refId: "sh", kind: "shell", cwd: root, createdAt: "2026-09-21T00:00:00.000Z", cols: 80, rows: 24 };
  await writeFile(indexPath, JSON.stringify({ version: 1, sessions: [record], unclaimedPanes: ["pane"] }), "utf8");
  t.mock.method(console, "error", () => {});
  const tmux = {
    ...fakeTmux(Promise.resolve(true)),
    listSessions: async () => {
      throw new Error("tmux list-sessions failed (1): ");
    },
    windowSizes: async () => new Map(),
    setWindowSizeLatest: async () => undefined,
    scrubGlobalSecrets: async () => undefined,
    sessionEnv: async () => null,
  } as Partial<Tmux> as Tmux;
  const mgr = new SessionManager(shRegistry([]), tmux, indexPath);
  try {
    await mgr.reattach();
    assert.deepEqual(mgr.list().map((s) => [s.id, s.status]), [["one", "running"]]);
    assert.deepEqual(mgr.unclaimedPanes(), ["pane"]);
    const written = JSON.parse(await readFile(indexPath, "utf8")) as { sessions: Array<{ id: string }>; unclaimedPanes: string[] };
    assert.deepEqual([written.sessions.map((s) => s.id), written.unclaimedPanes], [["one"], ["pane"]]);
  } finally {
    mgr.closeAll();
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: panes an unreadable index lost while tmux could not list them are unclaimed, not reaped, at a later boot", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-unlisted-"));
  const indexPath = join(root, "sessions.json");
  await writeFile(indexPath, "{", "utf8");
  t.mock.method(console, "error", () => {});
  const killed: string[] = [];
  /** A boot; `live` null: tmux cannot tell. */
  const boot = async (live: string[] | null) => {
    const tmux = {
      ...fakeTmux(Promise.resolve(true)),
      listSessions: async () => {
        if (live === null) throw new Error("tmux list-sessions failed (1): ");
        return live;
      },
      windowSizes: async () => new Map(),
      setWindowSizeLatest: async () => undefined,
      scrubGlobalSecrets: async () => undefined,
      sessionEnv: async () => null,
      killSession: async (id: string) => void killed.push(id),
    } as Partial<Tmux> as Tmux;
    const mgr = new SessionManager(shRegistry([]), tmux, indexPath);
    const complete = await mgr.reattach().then(() => true, () => false);
    return { complete, unclaimed: mgr.unclaimedPanes() };
  };
  try {
    // Not complete: the boot sweeps would take what the panes still use for orphans.
    assert.deepEqual(await boot(null), { complete: false, unclaimed: [] });
    assert.deepEqual(await boot(null), { complete: false, unclaimed: [] });
    assert.deepEqual(await boot(["pane"]), { complete: true, unclaimed: ["pane"] });
    assert.deepEqual(killed, []);
    assert.deepEqual(await boot(["pane", "orphan"]), { complete: true, unclaimed: ["pane"] });
    assert.deepEqual(killed, ["orphan"]);
  } finally {
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: a boot that finds only the corrupt index an earlier one moved aside is no first run: its panes are unclaimed, not reaped", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-aside-"));
  const indexPath = join(root, "sessions.json");
  await writeFile(indexPath, "{", "utf8");
  t.mock.method(console, "error", () => {});
  const killed: string[] = [];
  const boot = async () => {
    const tmux = {
      ...fakeTmux(Promise.resolve(true)),
      listSessions: async () => ["pane"],
      windowSizes: async () => new Map(),
      setWindowSizeLatest: async () => undefined,
      scrubGlobalSecrets: async () => undefined,
      sessionEnv: async () => null,
      killSession: async (id: string) => void killed.push(id),
    } as Partial<Tmux> as Tmux;
    const mgr = new SessionManager(shRegistry([]), tmux, indexPath);
    const complete = await mgr.reattach().then(() => true, () => false);
    await drainSessionIndexWrites(indexPath);
    return { complete, unclaimed: mgr.unclaimedPanes() };
  };
  try {
    assert.deepEqual(await boot(), { complete: false, unclaimed: ["pane"] });
    // As if that daemon had ended before it wrote the new index.
    await rm(indexPath);
    assert.deepEqual(await boot(), { complete: false, unclaimed: ["pane"] });
    assert.deepEqual(await boot(), { complete: true, unclaimed: ["pane"] });
    assert.deepEqual(killed, []);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: a tab whose attach client ended while its pane runs on is attached again by the next input", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-detached-"));
  let asked!: () => void;
  const checking = new Promise<void>((resolve) => (asked = resolve));
  let attached = 0;
  const tmux = {
    ...fakeTmux(Promise.resolve(true), asked),
    attachArgs: () => {
      attached += 1;
      return ["-V"];
    },
  } as Partial<Tmux> as Tmux;
  const mgr = new SessionManager(shRegistry([]), tmux, join(root, "sessions.json"));
  try {
    const { id } = await mgr.create({ kind: "shell", refId: "sh", projectPath: root, cwd: root });
    await checking;
    await setImmediate();
    assert.equal(mgr.get(id)?.status, "running");
    assert.equal(attached, 1);
    mgr.input(id, "x");
    assert.equal(attached, 2);
  } finally {
    mgr.closeAll();
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: a tab and an unclaimed pane's account are kept while tmux cannot tell whether the session ended", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orquester-session-untold-"));
  const indexPath = join(root, "sessions.json");
  await writeFile(indexPath, "{", "utf8");
  t.mock.method(console, "error", () => {});
  let asked!: () => void;
  const checking = new Promise<void>((resolve) => (asked = resolve));
  let attached = 0;
  let answer = async (): Promise<boolean> => {
    asked();
    throw new Error("tmux has-session failed (1): ");
  };
  const tmux = {
    ...fakeTmux(Promise.resolve(true)),
    hasSession: () => answer(),
    listSessions: async () => ["pane"],
    windowSizes: async () => new Map(),
    setWindowSizeLatest: async () => undefined,
    scrubGlobalSecrets: async () => undefined,
    sessionEnv: async () => null,
    attachArgs: () => {
      attached += 1;
      return ["-V"];
    },
  } as Partial<Tmux> as Tmux;
  const mgr = new SessionManager(shRegistry([]), tmux, indexPath, { allAccountIds: () => ["acc-1"] });
  try {
    await assert.rejects(mgr.reattach());
    const { id } = await mgr.create({ kind: "shell", refId: "sh", projectPath: root, cwd: root });
    await checking;
    await setImmediate();
    assert.equal(mgr.get(id)?.status, "running");
    mgr.input(id, "x");
    assert.equal(attached, 2);

    await mgr.releaseEndedPanes();
    assert.deepEqual([...mgr.unclaimedAccountIds()], ["acc-1"]);
    answer = async () => false;
    await mgr.releaseEndedPanes();
    assert.deepEqual([...mgr.unclaimedAccountIds()], []);
  } finally {
    mgr.closeAll();
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});

test("tmux: the account of a pane that lost its record is held until the pane ends, and every account while it is unknown", async (t) => {
  const tmux = await makeTestTmux(t, "orquester-session-unclaimed-");
  if (!tmux) return t.skip("no tmux");
  const root = await mkdtemp(join(tmpdir(), "orquester-session-unclaimed-"));
  const indexPath = join(root, "sessions.json");
  const options = {
    resolveExtraEnv: (_entry: RegistryEntry, ctx: { accountId?: string }) => (ctx.accountId ? { env: {}, accountId: ctx.accountId } : null),
    allAccountIds: () => ["acc-1", "acc-2"],
  };
  const registry = (kind: RegistryEntry["kind"]) => shRegistry(["-c", "sleep 600"], kind);
  const request = { refId: "sh", projectPath: root, cwd: root };
  t.mock.method(console, "error", () => {});
  /** The daemon after a restart that finds a corrupt index. */
  const restarted = async (): Promise<SessionManager> => {
    await drainSessionIndexWrites();
    await writeFile(indexPath, "{", "utf8");
    const manager = new SessionManager(registry("shell"), tmux, indexPath, options);
    await assert.rejects(manager.reattach());
    return manager;
  };
  try {
    const before = new SessionManager(registry("agent"), tmux, indexPath, options);
    const pinned = await before.create({ ...request, kind: "agent", accountId: "acc-1" });
    await before.create({ ...request, kind: "agent" });
    await new SessionManager(registry("shell"), tmux, indexPath).create({ ...request, kind: "shell" });
    before.shutdown();

    const known = await restarted();
    assert.equal(known.unclaimedPanes().length, 3);
    assert.deepEqual([...known.liveAccountIds()], ["acc-1"], "neither a shell nor a System launch holds an account");
    await known.releaseEndedPanes();
    assert.deepEqual([...known.unclaimedAccountIds()], ["acc-1"]);
    await tmux.killSession(pinned.id);
    await known.releaseEndedPanes();
    assert.deepEqual([...known.liveAccountIds()], []);

    // An agent launched by a daemon that did not note the account.
    await tmux.newSession({ id: "older", cols: 80, rows: 24, cwd: root, env: { ORQUESTER_SESSION_ID: "older" }, bin: "sleep", args: ["600"] });
    const unknown = await restarted();
    assert.deepEqual([...unknown.liveAccountIds()], ["acc-1", "acc-2"]);
  } finally {
    await drainSessionIndexWrites();
    await rm(root, { recursive: true, force: true });
  }
});
