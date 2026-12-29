import assert from "node:assert/strict";
import { lstat, mkdir, mkdtemp, readFile, readdir, readlink, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { CODEX_STATE_DB_FILE, codexStateDbPresent, seedCodexHome, type SeedCodexHomeOptions } from "./codex-seed.ts";

const FAKE = fileURLToPath(new URL("./testing/fake-codex-seed.mjs", import.meta.url));

interface LogLine {
  pid: number;
  event: string;
  sessions?: string;
  method?: string;
}

describe("seedCodexHome", () => {
  let root: string;
  let codexHome: string;
  let sessionsTarget: string;
  let logFile: string;

  beforeEach(async () => {
    root = await mkdtemp(join(tmpdir(), "codex-seed-"));
    codexHome = join(root, "profile-home");
    sessionsTarget = join(root, "account-home", "sessions");
    logFile = join(root, "fake.log");
    await mkdir(codexHome, { recursive: true });
    await mkdir(sessionsTarget, { recursive: true });
    await writeFile(join(sessionsTarget, "rollout-1.jsonl"), "{}\n");
  });

  afterEach(async () => {
    await rm(root, { recursive: true, force: true });
  });

  function options(env: Record<string, string> = {}, extra: Partial<SeedCodexHomeOptions> = {}): SeedCodexHomeOptions {
    return {
      codexHome,
      sessionsTarget,
      codexBin: process.execPath,
      args: [FAKE, "app-server"],
      env: { PATH: process.env.PATH ?? "", HOME: root, FAKE_SEED_LOG: logFile, ...env },
      // The fake is a Node script: generous on a loaded host.
      timeoutMs: 60_000,
      ...extra
    };
  }

  async function events(): Promise<LogLine[]> {
    try {
      return (await readFile(logFile, "utf8"))
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line) as LogLine);
    } catch {
      return [];
    }
  }

  /** Every child that started, all of them gone. */
  async function goneChildren(): Promise<number[]> {
    const started = (await events()).filter((line) => line.event === "start").map((line) => Number(line.pid));
    for (const pid of started) {
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" }, `child ${pid} is gone`);
    }
    return started;
  }

  async function assertLinked(): Promise<void> {
    const sessions = join(codexHome, "sessions");
    assert.ok((await lstat(sessions)).isSymbolicLink());
    assert.equal(await readlink(sessions), sessionsTarget);
    assert.deepEqual(await readdir(sessions), ["rollout-1.jsonl"]);
  }

  it("seeds a fresh home on an empty real sessions/ directory, then links it", async () => {
    assert.equal(await codexStateDbPresent(codexHome), false);
    await seedCodexHome(options());
    await assertLinked();
    assert.equal(await codexStateDbPresent(codexHome), true);
    const log = await events();
    assert.equal(log.filter((line) => line.event === "start").length, 1);
    // Codex saw an EMPTY real directory while it built its DB.
    assert.deepEqual(log.find((line) => line.event === "initialize")?.sessions, "empty-dir");
    assert.ok(log.some((line) => line.event === "notification" && line.method === "initialized"));
    // It exited on stdin EOF (a clean shutdown).
    assert.ok(log.some((line) => line.event === "exit"));
    // No staging leftovers.
    assert.deepEqual((await readdir(codexHome)).sort(), [CODEX_STATE_DB_FILE, "sessions"].sort());
  });

  it("fails when Codex answers without creating the expected DB, linking nothing", async () => {
    await assert.rejects(seedCodexHome(options({ FAKE_SEED_DB: "state_6.sqlite" })), /state_5\.sqlite was not created/);
    assert.ok((await lstat(join(codexHome, "sessions"))).isDirectory());
  });

  it("kills a Codex that never answers initialize and reports the deadline", async () => {
    await assert.rejects(seedCodexHome(options({ FAKE_SEED_HANG: "1" }, { timeoutMs: 300 })), /timed out/);
    // Under load the deadline can fire before the fake has even installed its
    // handlers (no "exit" line then), so check the process itself: every child
    // that started must be gone once seeding has rejected.
    await goneChildren();
    assert.ok((await lstat(join(codexHome, "sessions"))).isDirectory());
  });

  it("kills a Codex that does not exit on stdin EOF and still links", async () => {
    await seedCodexHome(options({ FAKE_SEED_IGNORE_EOF: "1" }, { exitGraceMs: 100 }));
    // Under load SIGKILL can end it before its SIGTERM handler has run (no "exit" line then).
    assert.equal((await goneChildren()).length, 1);
    await assertLinked();
  });

  it("reports a binary that cannot be started", async () => {
    await assert.rejects(seedCodexHome(options({}, { codexBin: join(root, "no-such-codex"), args: ["app-server"] })), /Seeding/);
  });
});
