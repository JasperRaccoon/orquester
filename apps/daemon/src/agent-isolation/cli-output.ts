/**
 * Agent isolation — runs an agent CLI once and answers what it printed.
 */

import { withDeadline } from "../agent-host/support/deadline.ts";
import { describeExit, spawnProviderChild } from "../agent-host/support/spawn.ts";

const MAX_STDOUT_BYTES = 8 * 1024 * 1024;

/**
 * Runs `command` with stdin closed and answers its stdout. Never throws: a
 * spawn failure, a non-zero exit (with the last stderr lines), a deadline or
 * an output over 8 MB is `{ ok: false, error }`, the error naming `label`.
 */
export async function cliOutput(options: {
  command: string;
  args: readonly string[];
  env: Readonly<Record<string, string>>;
  cwd: string;
  /** The command as error messages name it. */
  label: string;
  timeoutMs: number;
}): Promise<{ ok: true; stdout: string } | { ok: false; error: string }> {
  const { command, args, env, cwd, label, timeoutMs } = options;
  let child;
  try {
    child = spawnProviderChild({ command, args, env: { ...env }, cwd });
  } catch (error) {
    return { ok: false, error: `${label} could not start: ${error instanceof Error ? error.message : String(error)}` };
  }
  child.stdin.end();
  const stdout: Buffer[] = [];
  let stdoutBytes = 0;
  let stderr = "";
  child.stdout.on("data", (chunk: Buffer) => {
    if (stdoutBytes < MAX_STDOUT_BYTES) stdout.push(chunk);
    stdoutBytes += chunk.length;
  });
  child.stderr.setEncoding("utf8").on("data", (chunk: string) => {
    stderr = (stderr + chunk).slice(-2048);
  });
  let reason;
  try {
    reason = await withDeadline(child.exited, {
      label,
      timeoutMs,
      onTimeout: () => {
        void child.kill();
      }
    });
  } catch (error) {
    await child.kill();
    return { ok: false, error: error instanceof Error ? error.message : String(error) };
  }
  const tail = stderr.trim().split("\n").slice(-3).join("\n");
  if (reason.kind !== "exit" || reason.code !== 0) {
    return { ok: false, error: `${label} ${describeExit(reason)}${tail ? `: ${tail}` : ""}` };
  }
  if (stdoutBytes > MAX_STDOUT_BYTES) {
    return { ok: false, error: `${label} printed more than ${MAX_STDOUT_BYTES} bytes` };
  }
  return { ok: true, stdout: Buffer.concat(stdout).toString("utf8") };
}
