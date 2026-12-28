/**
 * Codex adapter — a probe whose child dies before it answers fails at once.
 *
 * A probe (`runProbe`, `index.ts`) handshakes a short-lived `codex app-server`
 * and never watched that child: one that exited before answering left the
 * probe waiting on `initialize` until the 30 s handshake deadline. That timer
 * is ref'd by design (`support/deadline.ts`), so every session start — which
 * forks a probe for its cwd — could hold the process half a minute after the
 * child was gone: the seam tests idled ~30 s after their last assertion
 * whenever their teardown removed the mock before the forked probe's child
 * had read it.
 */

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { after, describe, it } from "node:test";

import { withDeadline } from "../../support/deadline.ts";
import { createCodexAdapter } from "./index.ts";
import { createFakeContext, writeMockCodexServer } from "./testing.ts";

const cleanups: (() => void | Promise<void>)[] = [];
after(async () => {
  for (const cleanup of cleanups) {
    await cleanup();
  }
});

describe("codex adapter — the probe's child", () => {
  it("a probe whose child exits before answering fails at once, not at the handshake deadline", async () => {
    const server = writeMockCodexServer({ hangOnInitialize: true, exitAfterMs: 0, exitCode: 1 });
    cleanups.push(() => rmSync(server.dir, { recursive: true, force: true }));
    const { context, abort } = createFakeContext({ resolveBin: () => Promise.resolve(server.bin) });
    const adapter = await createCodexAdapter(context);
    cleanups.push(async () => {
      await adapter.stopAll();
      abort.abort();
    });

    // A third of the handshake window: the probe must end with its child.
    const snapshot = await withDeadline(adapter.refreshSnapshot(), {
      label: "the probe of a dead child",
      timeoutMs: 10_000
    });
    assert.equal(snapshot.status, "error");
    assert.match(String(snapshot.message), /exited/);
  });

  it("a probe for an account runs under that account's home", async () => {
    const server = writeMockCodexServer({});
    cleanups.push(() => rmSync(server.dir, { recursive: true, force: true }));
    const homes: string[] = [];
    const base = createFakeContext({ resolveBin: () => Promise.resolve(server.bin) });
    const { context, abort } = createFakeContext({
      resolveBin: () => Promise.resolve(server.bin),
      buildEnv: (input) => {
        homes.push(input.home.path);
        return base.context.buildEnv(input);
      }
    });
    const adapter = await createCodexAdapter(context);
    cleanups.push(async () => {
      await adapter.stopAll();
      abort.abort();
      base.abort.abort();
    });

    await adapter.refreshSnapshot({ home: { kind: "account", accountId: "acct", path: "/accounts/acct/home" } });
    assert.deepEqual(homes, ["/accounts/acct/home"]);
  });

  it("a codex installed after the host started is found by the next probe", async () => {
    const server = writeMockCodexServer({});
    cleanups.push(() => rmSync(server.dir, { recursive: true, force: true }));
    let installed = false;
    const { context, abort } = createFakeContext({
      resolveBin: () => Promise.resolve(installed ? server.bin : null)
    });
    const adapter = await createCodexAdapter(context);
    cleanups.push(async () => {
      await adapter.stopAll();
      abort.abort();
    });

    assert.equal((await adapter.refreshSnapshot()).installed, false);

    installed = true;
    const snapshot = await adapter.refreshSnapshot();
    assert.equal(snapshot.installed, true);
    assert.ok(snapshot.models.length > 0, "the probe reads the installed CLI's catalogue");
  });

  it("a failed probe is not an outdated codex: a start names the failure, and the next one probes again", async () => {
    const dying = writeMockCodexServer({ hangOnInitialize: true, exitAfterMs: 0, exitCode: 1 });
    const outdated = writeMockCodexServer({ version: "0.100.0" });
    const server = writeMockCodexServer({});
    cleanups.push(() => {
      for (const { dir } of [dying, outdated, server]) rmSync(dir, { recursive: true, force: true });
    });
    let bin = dying.bin;
    const { context, abort } = createFakeContext({ resolveBin: () => Promise.resolve(bin) });
    const adapter = await createCodexAdapter(context);
    cleanups.push(async () => {
      await adapter.stopAll();
      abort.abort();
    });
    const start = () =>
      adapter.startSession({
        threadId: "t1",
        cwd: process.cwd(),
        home: { kind: "system", path: server.dir },
        runtimeMode: "approval-required",
        modelSelection: { model: "gpt-5.5" }
      });

    await assert.rejects(start(), /could not be checked on this host: .*exited/);

    // An outdated CLI that was replaced since: its old version says nothing about the one that failed.
    bin = outdated.bin;
    await assert.rejects(start(), /codex 0\.100\.0 is below the required/);
    bin = dying.bin;
    await adapter.refreshSnapshot();
    await assert.rejects(start(), /could not be checked on this host: .*exited/);

    bin = server.bin;
    await start();
    assert.equal(adapter.hasSession("t1"), true);

    // The version the good probe read outlives a later failure.
    bin = dying.bin;
    const failed = await adapter.refreshSnapshot();
    assert.equal(failed.status, "error");
    assert.equal(failed.version, "0.154.0");
  });
});
