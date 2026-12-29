import assert from "node:assert/strict";
import { ChildProcess } from "node:child_process";
import test from "node:test";

import { getPriority } from "node:os";

import { exitOutcome, spawnProviderChild } from "./spawn.ts";

const NODE = process.execPath;

function child(script: string, extra: Partial<Parameters<typeof spawnProviderChild>[0]> = {}) {
  return spawnProviderChild({
    command: NODE,
    args: ["-e", script],
    env: { PATH: "/usr/bin:/bin", HOME: "/tmp" },
    cwd: process.cwd(),
    ...extra
  });
}

test("records the pid and resolves with the exit code", async () => {
  const proc = child("process.exit(3)");
  assert.equal(typeof proc.pid, "number");
  assert.ok((proc.pid ?? 0) > 0);
  const reason = await proc.exited;
  assert.deepEqual(reason, { kind: "exit", code: 3, signal: null });
  assert.equal(proc.hasExited(), true);
  assert.deepEqual(proc.exitReason(), reason);
});

test("a child that got no file descriptors is a spawn error, with streams that end", async (t) => {
  // As Node leaves a child on EMFILE: no streams, and its `error` on the next tick.
  t.mock.method(ChildProcess.prototype as unknown as { spawn(): number }, "spawn", function (this: ChildProcess) {
    process.nextTick(() => this.emit("error", Object.assign(new Error("spawn EMFILE"), { code: "EMFILE" })));
    return -24;
  });
  const proc = child("");
  proc.stdin.end("input");
  const chunks: Buffer[] = [];
  for await (const chunk of proc.stdout) chunks.push(chunk as Buffer);
  assert.deepEqual(chunks, []);
  const reason = await proc.exited;
  assert.equal(reason.kind === "spawn-error" && reason.error.message, "spawn EMFILE");
});

test("stderr is piped, not discarded", async () => {
  const proc = child("process.stderr.write('boom\\n'); process.exit(1)");
  const chunks: Buffer[] = [];
  proc.stderr.on("data", (c: Buffer) => chunks.push(c));
  await proc.exited;
  assert.equal(Buffer.concat(chunks).toString("utf8"), "boom\n");
});

test("a write the child no longer reads is not an uncaught error", async () => {
  const proc = child("require('fs').closeSync(0); process.stdout.write('up'); setInterval(() => {}, 1000)");
  const closed = new Promise<void>((resolve) => proc.stdin.once("close", () => resolve()));
  await new Promise<void>((resolve) => proc.stdout.once("data", () => resolve()));
  proc.stdin.write("{}\n");
  await closed;
  assert.match(String(proc.stdin.errored), /EPIPE|ECONNRESET/);
  await proc.kill();
});

test("the child runs at a lower CPU priority than the host", { skip: process.platform === "win32" }, async () => {
  const proc = child("process.stdout.write(String(require('node:os').getPriority()))");
  const chunks: Buffer[] = [];
  proc.stdout.on("data", (c: Buffer) => chunks.push(c));
  assert.deepEqual(await proc.exited, { kind: "exit", code: 0, signal: null });
  // Relative to whatever this runner itself was started at; 19 is the floor.
  const parentPriority = getPriority();
  const childPriority = Number(Buffer.concat(chunks).toString("utf8"));
  assert.ok(childPriority > parentPriority || (parentPriority === 19 && childPriority === 19));
});

test("kill escalates SIGTERM to SIGKILL past the grace deadline", async () => {
  // Ignores SIGTERM and keeps an interval alive, so only SIGKILL ends it.
  const proc = child(
    "process.on('SIGTERM', () => {}); setInterval(() => {}, 1000); process.stdout.write('up')",
    { killGraceMs: 150 }
  );
  await new Promise<void>((resolve) => proc.stdout.once("data", () => resolve()));

  const reason = await proc.kill();
  assert.equal(reason.kind, "signal");
  assert.equal(reason.signal, "SIGKILL");
});

test("kill is idempotent and safe after the child is already gone", async () => {
  const proc = child("process.exit(0)");
  await proc.exited;
  const a = await proc.kill();
  const b = await proc.kill();
  assert.deepEqual(a, b);
  assert.deepEqual(a, { kind: "exit", code: 0, signal: null });
});

test("exitOutcome follows the rule", () => {
  const zero = { kind: "exit", code: 0, signal: null } as const;
  const nonZero = { kind: "exit", code: 2, signal: null } as const;

  assert.equal(exitOutcome(zero, false).status, "stopped");
  assert.equal(exitOutcome(zero, false).exitKind, "graceful");
  assert.equal(exitOutcome(nonZero, false).status, "error");
  assert.equal(exitOutcome(nonZero, false).exitKind, "error");
  // A host-initiated close is graceful whatever the code.
  assert.equal(exitOutcome(nonZero, true).exitKind, "graceful");
  assert.equal(exitOutcome(nonZero, true).status, "stopped");
});
