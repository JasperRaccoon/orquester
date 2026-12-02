import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import test from "node:test";

import type { BoxExecOptions, BoxProcess } from "../boxes/contracts.ts";
import { restartMachine, type RestartLink } from "./restart.ts";

const JASPER = { id: "ts:nJASPER", name: "jasper", os: "linux" as const };

/** An `orq-agent` link whose process ends as `exit` says, after printing `stderr`. */
function link(sys: { isRoot: boolean; canElevate: boolean }, exit: { code: number | null; signal: NodeJS.Signals | null; stderr?: string }) {
  const ran: BoxExecOptions[] = [];
  const fake: RestartLink = {
    connected: true,
    sys: { user: "jasper", ...sys } as RestartLink["sys"],
    exec(options) {
      ran.push(options);
      const proc = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), stderr: new PassThrough() });
      queueMicrotask(() => {
        proc.stderr.end(exit.stderr ?? "");
        proc.stdout.end();
        proc.emit("exit", exit.code, exit.signal);
      });
      return proc as unknown as BoxProcess;
    }
  };
  return { fake, ran };
}

test("a non-root Linux machine restarts through sudo -n; the link dropping mid-command counts as restarting", async () => {
  const { fake, ran } = link({ isRoot: false, canElevate: true }, { code: null, signal: "SIGHUP" });
  assert.deepEqual(await restartMachine(JASPER, fake), { restarting: true });
  assert.deepEqual([ran[0]?.command, ran[0]?.args], ["sudo", ["-n", "shutdown", "-r", "now"]]);
});

test("without passwordless sudo nothing runs and the account is named; a refused command reports its last line", async () => {
  const unelevated = link({ isRoot: false, canElevate: false }, { code: 0, signal: null });
  const refused = await restartMachine(JASPER, unelevated.fake);
  assert.equal(refused.problem?.code, "sudo-unavailable");
  assert.match(refused.problem?.message ?? "", /runs as jasper/);
  assert.deepEqual(unelevated.ran, []);

  const failing = link({ isRoot: true, canElevate: true }, { code: 1, signal: null, stderr: "Failed to talk to init daemon.\n" });
  const failed = await restartMachine(JASPER, failing.fake);
  assert.equal(failed.restarting, false);
  assert.equal(failed.problem?.code, "restart-failed");
  assert.match(failed.problem?.message ?? "", /Failed to talk to init daemon\.$/);
});
