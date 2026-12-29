/**
 * the cold snapshot budget.
 *
 * The defect, measured on a real host: the first
 * `POST /api/agent/providers/opencode/refresh` answered an error after
 * **10 435 ms**, because the host wrapped the whole probe in the 10 s auth
 * window while the probe had to *start* an `opencode serve` (seconds) before it
 * could read a 4.3 MB catalogue (more seconds). The same call warm takes
 * ~474 ms → ~34 ms. So the user's first visit to Settings showed no OpenCode at
 * all and had to retry blind.
 *
 * The fix is two-phase and budgeted as such: wait for readiness, then read the
 * catalogue, with the host's ceiling for this one probe covering both
 * ({@link OPENCODE_SNAPSHOT_TIMEOUT_MS}). These tests drive the real adapter
 * against the scripted mock peer in `testing/peer.ts`, whose `slow` mode binds
 * its port and *then* holds the readiness line — exactly the window the budget
 * used to be spent in — until the test signals it.
 *
 * Peer startup ends when the test signals readiness. The registry's custom
 * timeout contract is owned by orchestration/provider-snapshots.test.ts.
 */

import assert from "node:assert/strict";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";

import type { AdapterContext } from "../../adapter.ts";
import { createOpenCodeAdapter } from "./index.ts";
import { MINIMUM_OPENCODE_VERSION } from "./semver.ts";
import { makePeer, type Peer } from "./testing/peer.ts";

function peerCtx(
  peer: Peer,
  env: Record<string, string>,
  onWarn: (message: string, fields?: unknown) => void = () => undefined
): AdapterContext {
  return {
    logger: {
      debug: () => undefined,
      info: () => undefined,
      warn: onWarn,
      error: () => undefined
    },
    clock: { now: () => new Date(0), nowIso: () => "2026-09-21T00:00:00.000Z" },
    ids: { eventId: () => "e", messageId: (p) => p, uuid: () => "u" },
    resolveAttachmentPath: async () => join(peer.dir, "a"),
    attachmentsDir: () => peer.dir,
    logRawFrame: () => undefined,
    buildEnv: () => ({
      PATH: process.env.PATH ?? "",
      HOME: peer.dir,
      TMPDIR: peer.dir,
      ...env
    }),
    resolveBin: async () => peer.bin,
    tmpDir: () => peer.dir,
    signal: new AbortController().signal
  } as AdapterContext;
}

// ---------------------------------------------------------------------------
// The behaviour, against a slow-starting peer
// ---------------------------------------------------------------------------

/**
 * The slow peers a test's adapter starts, as they say on stderr (which the
 * pool logs as a warning) that they are bound and not ready: `bound(n)`
 * settles with the n-th one's pid, which `ready` signals to announce.
 */
function slowPeers(): {
  onWarn: (message: string, fields?: unknown) => void;
  bound: (index: number) => Promise<number>;
  ready: (pid: number) => void;
  pids: number[];
} {
  const pids: number[] = [];
  let waiters: { index: number; resolve: (pid: number) => void }[] = [];
  const onWarn = (_message: string, fields?: unknown): void => {
    const line = (fields as { line?: unknown } | undefined)?.line;
    const match = typeof line === "string" ? /bound, not ready \(pid (\d+)\)/.exec(line) : null;
    if (match === null) {
      return;
    }
    pids.push(Number(match[1]));
    waiters = waiters.filter((waiter) => {
      if (pids.length <= waiter.index) {
        return true;
      }
      waiter.resolve(pids[waiter.index]!);
      return false;
    });
  };
  const bound = (index: number): Promise<number> =>
    pids.length > index
      ? Promise.resolve(pids[index]!)
      : new Promise((resolve) => waiters.push({ index, resolve }));
  return { onWarn, bound, ready: (pid) => void process.kill(pid, "SIGUSR2"), pids };
}

/** One turn of the event loop: whatever was queued has run. */
function nextTurn(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

test("a cold probe waits for readiness and reads the catalogue; the next probe reuses its project server", async () => {
  const peer = makePeer();
  const peers = slowPeers();
  const adapter = await createOpenCodeAdapter(peerCtx(peer, { MOCK_MODE: "slow" }, peers.onWarn));
  try {
    let settled = false;
    const probe = adapter.refreshSnapshot({ cwd: peer.dir }).finally(() => {
      settled = true;
    });
    // The server is up, its port bound, and it has not said it is ready.
    const pid = await peers.bound(0);
    await nextTurn();
    // It waits for the readiness line instead of giving up on the start...
    const settledBeforeReady = settled;
    peers.ready(pid);
    assert.equal(settledBeforeReady, false, "the probe returned before the peer was ready");
    const snapshot = await probe;
    // ...and then actually reads the catalogue off the server it started.
    assert.equal(snapshot.status, "ready");
    assert.deepEqual(
      snapshot.models.map((model) => model.slug),
      ["openrouter/google/gemini-3.1-flash-lite"]
    );
    assert.equal(snapshot.auth.status, "authenticated");
    assert.ok(snapshot.skills.some((skill) => skill.name === "review"));

    // A different spelling of the same project: it must ride the warm server,
    // not start a second one (the probe keys the pool like a session),
    // which would wait on a readiness line nobody signals.
    const warm = adapter.refreshSnapshot({ cwd: `${peer.dir}/./` });
    const anotherStart = peers.bound(1).then((pid) => {
      peers.ready(pid);
      return "started another server" as const;
    });
    const first = await Promise.race([warm.then(() => "warm" as const), anotherStart]);
    assert.equal(first, "warm");
    assert.equal(peers.pids.length, 1, "one server for the project");
    assert.equal((await warm).status, "ready");
  } finally {
    await adapter.stopAll();
    peer.cleanup();
  }
});

test("the cwd-less refresh reads the CLI catalogue without creating a session", async () => {
  // "Catalogue fallbacks". The host's background refresh never carries a
  // cwd, so without this the OpenCode card sat with no models and unknown auth
  // until a thread opened. The CLI and `opencode serve` share one SQLite file,
  // so this path must also not start a server — asserted, not assumed.
  const peer = makePeer();
  const adapter = await createOpenCodeAdapter(peerCtx(peer, { MOCK_MODE: "ok" }));
  try {
    const snapshot = await adapter.refreshSnapshot();
    assert.equal(snapshot.installed, true);
    assert.deepEqual(
      snapshot.models.map((model) => model.slug),
      ["openrouter/google/gemini-3.1-flash-lite"]
    );
    // `connected` is inferred from the models the CLI printed — there is no
    // `opencode auth list` to ask.
    assert.equal(snapshot.auth.status, "authenticated");
    assert.ok(snapshot.skills.some((skill) => skill.name === "review"));
    assert.deepEqual(adapter.listSessions(), []);
  } finally {
    await adapter.stopAll();
    peer.cleanup();
  }
});

test("a catalogue failure degrades the snapshot while retaining available skills", async () => {
  // Phase two failing is not phase one failing: the server is up, so the probe
  // answers promptly with what it could read rather than burning the ceiling.
  const peer = makePeer();
  const adapter = await createOpenCodeAdapter(
    peerCtx(peer, { MOCK_MODE: "ok", MOCK_PROVIDER_STATUS: "500" })
  );
  try {
    const snapshot = await adapter.refreshSnapshot({ cwd: peer.dir });
    // a failed `/provider` costs the models, never the whole snapshot.
    assert.equal(snapshot.installed, true);
    assert.deepEqual(snapshot.models, []);
    assert.equal(snapshot.status, "degraded");
    assert.ok(snapshot.skills.some((skill) => skill.name === "review"));
  } finally {
    await adapter.stopAll();
    peer.cleanup();
  }
});

test("an unread version is not served from the cache: the next refresh reads it again", async () => {
  // `opencode --version` is a cold Bun start; on a loaded host it outran the
  // probe window, and the "Could not read an OpenCode version" snapshot was then
  // served for the whole TTL — a good install looked broken for five minutes.
  const peer = makePeer();
  const env: Record<string, string> = { MOCK_MODE: "ok", MOCK_VERSION: "not a version" };
  const adapter = await createOpenCodeAdapter(peerCtx(peer, env));
  try {
    const unread = await adapter.refreshSnapshot();
    assert.match(unread.message ?? "", /Could not read an OpenCode version/);
    env.MOCK_VERSION = "1.19.3";
    const read = await adapter.refreshSnapshot();
    assert.equal(read.version, "1.19.3");
    assert.equal(read.installed, true);
    assert.doesNotMatch(read.message ?? "", /Could not read/);
  } finally {
    await adapter.stopAll();
    peer.cleanup();
  }
});

test("an update that rewrites the binary is re-probed, not answered from the TTL cache", async () => {
  // `npm update -g opencode-ai` rewrites the binary in place, and the daemon
  // then asks the host to refresh — which must see the new CLI.
  const peer = makePeer();
  const adapter = await createOpenCodeAdapter(peerCtx(peer, { MOCK_MODE: "ok" }));
  try {
    const before = await adapter.refreshSnapshot();
    assert.equal(before.version, MINIMUM_OPENCODE_VERSION);
    const shim = readFileSync(peer.bin, "utf8");
    writeFileSync(
      peer.bin,
      `${shim.replace(`MOCK_VERSION:-${MINIMUM_OPENCODE_VERSION}`, "MOCK_VERSION:-1.19.3")}# updated\n`
    );
    const after = await adapter.refreshSnapshot();
    assert.equal(after.version, "1.19.3");
  } finally {
    await adapter.stopAll();
    peer.cleanup();
  }
});

test("a binary that was removed, and one installed elsewhere, is noticed by the next refresh", async () => {
  // Uninstalled from one PATH directory and installed again into another one.
  const peer = makePeer();
  const other = makePeer();
  let bin: string | null = peer.bin;
  const ctx = peerCtx(peer, { MOCK_MODE: "ok" });
  const adapter = await createOpenCodeAdapter({ ...ctx, resolveBin: async () => bin });
  try {
    assert.equal((await adapter.refreshSnapshot()).installed, true);
    rmSync(peer.bin);
    bin = null;
    assert.equal((await adapter.refreshSnapshot()).installed, false);
    bin = other.bin;
    const moved = await adapter.refreshSnapshot({ cwd: other.dir });
    assert.equal(moved.version, MINIMUM_OPENCODE_VERSION);
    assert.equal(moved.status, "ready", "the project's server runs the new binary");
  } finally {
    await adapter.stopAll();
    peer.cleanup();
    other.cleanup();
  }
});
