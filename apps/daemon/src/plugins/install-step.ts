// What the plugin installers (ts-rust, the Knowledge Graph runtime) share: a bounded install step and tar.

import { execFile } from "node:child_process";

/**
 * The runner of one installer's steps: abort-aware, bounded by `timeoutMs` (0 = no own bound), and any
 * failure thrown as a `StepError` that names the step.
 */
export function installSteps<Step extends string>(StepError: new (step: Step, message: string) => Error) {
  return async <T>(name: Step, timeoutMs: number, signal: AbortSignal, body: (bounded: AbortSignal) => Promise<T>): Promise<T> => {
    const timeout = timeoutMs > 0 ? AbortSignal.timeout(timeoutMs) : null;
    const bounded = timeout ? AbortSignal.any([signal, timeout]) : signal;
    try {
      if (signal.aborted) throw new Error("cancelled");
      return await body(bounded);
    } catch (error) {
      if (error instanceof StepError) throw error;
      if (signal.aborted) throw new StepError(name, "cancelled");
      if (timeout?.aborted) throw new StepError(name, `timed out after ${Math.round(timeoutMs / 1000)}s`);
      throw new StepError(name, error instanceof Error ? error.message : String(error));
    }
  };
}

/** Runs `tar` (the daemon's own env without `env`); a failure throws its first line of stderr. */
export function runTar(args: string[], options: { cwd: string; env?: NodeJS.ProcessEnv; signal: AbortSignal }): Promise<void> {
  return new Promise((resolve, reject) => {
    execFile("tar", args, { ...options, windowsHide: true, maxBuffer: 4 * 1024 * 1024 }, (error, _stdout, stderr) => {
      if (!error) return resolve();
      const detail = String(stderr).trim().split(/\r?\n/)[0];
      reject(new Error(`tar failed: ${detail || error.message}`));
    });
  });
}
