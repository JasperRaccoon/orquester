import { execFile } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TestContext } from "node:test";
import { Tmux, tmuxAvailable, tmuxVersionOk } from "./tmux.ts";

/**
 * Build a Tmux against a throwaway `-S` socket (never the daemon's) in a temp dir named `prefix…`. Returns null
 * when tmux is unavailable/too old so the caller can t.skip(). Registers cleanup
 * that kills the dedicated server and removes its dir.
 */
export async function makeTestTmux(t: TestContext, prefix: string): Promise<Tmux | null> {
  if (!tmuxAvailable() || !tmuxVersionOk()) {
    return null;
  }
  const dir = await mkdtemp(join(tmpdir(), prefix));
  const socket = join(dir, "tmux.sock");
  t.after(async () => {
    await new Promise<void>((resolve) =>
      execFile("tmux", ["-S", socket, "kill-server"], () => resolve())
    );
    await rm(dir, { recursive: true, force: true });
  });
  return new Tmux(socket);
}
