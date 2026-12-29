import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, describe, test } from "node:test";

import { realClock } from "../clock.ts";
import { createSandboxRunner } from "../sandbox/sandbox.ts";
import { edge, FakeProjects, flush, InMemoryRunStore, node, workflow } from "../testing/fakes.ts";
import { createHarness } from "../testing/harness.ts";
import { createShellExecutor } from "./shell.ts";

const T = () => node("T", "trigger.manual");

describe("wait", () => {
  test("until HH:MM waits for the next such time in the block's time zone", async () => {
    // 10:00Z is 12:00 in Madrid (CEST): the next 09:00 there is tomorrow 07:00Z.
    const h = createHarness({
      workflows: [workflow("w1", [T(), node("W", "wait", { kind: "until", time: "09:00", timezone: "Europe/Madrid" })], [edge("T", "W")])]
    });
    const { runId } = await h.engine.run("w1", { input: "carry" });
    await flush();
    const block = (await h.runStore.load(runId!))!.blocks.W!;
    assert.equal(block.status, "waiting");
    assert.deepEqual(block.waitingOn, { kind: "timer", until: "2026-09-29T07:00:00.000Z", purpose: "wait" });
    h.clock.jump(21 * 60 * 60_000 - 1);
    await h.clock.advance(0);
    assert.equal((await h.runStore.load(runId!))!.status, "running");
    await h.clock.advance(1);
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(result.finalOutput, { kind: "manual", input: "carry" });
  });

  test("the workflow's own time zone applies when the block names none", async () => {
    const h = createHarness({
      workflows: [workflow("w1", [T(), node("W", "wait", { kind: "until", time: "12:30" })], [edge("T", "W")], { settings: { timezone: "Europe/Madrid" } })]
    });
    const { runId } = await h.engine.run("w1", {});
    await flush();
    assert.equal((await h.runStore.load(runId!))!.blocks.W!.waitingUntil, "2026-09-28T10:30:00.000Z");
    await h.engine.cancel(runId!);
    assert.equal((await h.engine.waitForRun(runId!)).status, "cancelled");
  });
});

describe("shell output caps", () => {
  let root: string;
  let projectPath: string;
  before(async () => {
    root = await mkdtemp(join(tmpdir(), "orq-wf-shell-"));
    projectPath = join(root, "ws", "app");
    await mkdir(projectPath, { recursive: true });
  });
  after(async () => {
    await rm(root, { recursive: true, force: true });
  });

  /** Runs `script` in a real sandbox, with `$K` the filtered secret `S3CRET-KEY`: the run's result, its Shell block and that block's output. */
  async function runShell(script: string) {
    const projects = new FakeProjects();
    projects.existing.add(projectPath);
    const h = createHarness({
      workflows: [
        workflow(
          "w1",
          [T(), node("S", "shell", { script, env: [{ name: "K", value: "{{ secrets.KEY | upper }}" }] })],
          [edge("T", "S")],
          { project: { kind: "existing", projectPath } }
        )
      ],
      executors: { shell: createShellExecutor() },
      runStore: new InMemoryRunStore(await mkdtemp(join(root, "runs-"))),
      projects,
      clock: realClock as never,
      sandbox: createSandboxRunner({ appdirTmp: root }) as never
    });
    await h.secrets.set("KEY", "s3cret-key");
    const { runId } = await h.engine.run("w1", {});
    const result = await h.engine.waitForRun(runId!);
    const run = (await h.engine.getRun(runId!))!;
    const output = (await h.engine.nodeOutput(runId!, "S")).output as { stdout: string; stderr: string; exitCode: number };
    return { result, block: run.blocks.S!, output };
  }

  test("stdout and stderr are the tails within the cap, with a warning; the whole log stays on disk", async () => {
    const { result, block, output } = await runShell("echo head; head -c 16777216 /dev/zero | tr '\\0' 'a'; echo tail; echo err-tail >&2");
    assert.equal(result.status, "succeeded");
    assert.ok(Buffer.byteLength(JSON.stringify(output)) <= 16 * 1024 * 1024);
    assert.ok(output.stdout.endsWith("tail\n"), "the tail is kept");
    assert.ok(!output.stdout.includes("head\n"), "the head is cut");
    assert.equal(output.stderr, "err-tail\n");
    assert.ok(block.warnings?.some((warning) => warning.length > 0), "truncation is reported");
    assert.ok((block.logs?.stdoutBytes ?? 0) > 16 * 1024 * 1024, "the log itself is whole");
  });

  test("a filtered secret the cut goes through is still redacted in the tail", async () => {
    // Each stream keeps 4 KiB less than half the cap: here from the secret's last characters on.
    const { block, output } = await runShell(`echo "$K"; head -c ${8 * 1024 * 1024 - 4096 - 5} /dev/zero | tr '\\0' 'a'`);
    assert.deepEqual(block.warnings, ["stdout was cut to its tail; the whole log is kept."]);
    assert.ok(output.stdout.startsWith("«secret:KEY | upper»\na"), output.stdout.slice(0, 40));
  });

  test("a stream that escaping makes too big is cut alone: the other one is not reported as cut", async () => {
    // A NUL is 6 bytes in JSON: 3 MB of them fit their tail, but not the output.
    const { block, output } = await runShell("head -c 3000000 /dev/zero; echo err >&2");
    assert.ok(output.stdout.length < 3_000_000);
    assert.equal(output.stderr, "err\n");
    assert.deepEqual(block.warnings, ["stdout was cut to its tail; the whole log is kept."]);
  });
});
