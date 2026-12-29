/**
 * Restart a paired machine (owner only, `machineRoutes.restart`): its `orq-agent` runs the OS's own
 * restart command over the box link. Windows' service runs elevated, so `shutdown.exe` needs
 * nothing more; Linux and macOS need root or passwordless `sudo -n` (Orquester never prompts). The
 * machine then drops off the tailnet and comes back Ready on its own, like after any restart.
 */

import type { MachineProblem, MachineSummary, RestartMachineResponse } from "@orquester/api";
import { headChars } from "@orquester/api/agent-chat";

import type { BoxConnection } from "../boxes/contracts.ts";
import { runBoxCommand, type BoxCommandSpec } from "../boxes/service/box-exec.ts";

/** Long enough for `shutdown` to queue the restart; the link usually drops before it returns. */
const RESTART_TIMEOUT_MS = 30_000;

export type RestartLink = Pick<BoxConnection, "connected" | "sys" | "exec">;

function restartCommand(machine: Pick<MachineSummary, "os">, link: RestartLink): BoxCommandSpec | null {
  // Five seconds' grace so the command answers before Windows goes down.
  if (machine.os === "windows") return { command: "shutdown.exe", args: ["/r", "/t", "5"] };
  if (link.sys.isRoot) return { command: "shutdown", args: ["-r", "now"] };
  if (link.sys.canElevate) return { command: "sudo", args: ["-n", "shutdown", "-r", "now"] };
  return null;
}

export async function restartMachine(machine: Pick<MachineSummary, "id" | "name" | "os">, link: RestartLink | null): Promise<RestartMachineResponse> {
  const problem = (code: MachineProblem["code"], message: string, fix?: string): RestartMachineResponse => ({
    restarting: false,
    problem: { code, machineId: machine.id, message, ...(fix ? { fix } : {}) }
  });
  if (!link?.connected) {
    return problem("machine-asleep", `${machine.name} isn't connected to Orquester, so it can't be restarted from here.`, `Restart ${machine.name} by hand, or Wake it if it is asleep.`);
  }
  const spec = restartCommand(machine, link);
  if (spec === null) {
    return problem(
      "sudo-unavailable",
      `orq-agent on ${machine.name} runs as ${link.sys.user}, who has no passwordless sudo, so it can't restart the machine.`,
      `Give ${link.sys.user} passwordless sudo for shutdown on ${machine.name}, or restart it by hand.`
    );
  }
  try {
    const result = await runBoxCommand(link, spec, { signal: AbortSignal.timeout(RESTART_TIMEOUT_MS) });
    // A link that dropped mid-command (`SIGHUP`, no exit code) is the machine going down.
    if (result.code === 0 || result.code === null) return { restarting: true };
    const last = result.tail.trim().split(/\r?\n/).at(-1)?.trim();
    return problem("restart-failed", last ? `${machine.name} refused the restart: ${headChars(last, 300)}` : `The restart command on ${machine.name} failed (exit ${result.code}).`, `Restart ${machine.name} by hand.`);
  } catch {
    // Timed out or could not start: if the link is gone, the restart is under way.
    if (!link.connected) return { restarting: true };
    return problem("restart-failed", `The restart command on ${machine.name} didn't answer.`, `Restart ${machine.name} by hand.`);
  }
}
