import { useCallback } from "react";
import type { AgentPrefs } from "@orquester/config";
import { useAppStore } from "../../store/app";

/**
 * The connected server's agent settings, and a save that tells: the store puts
 * the old value back when the server refuses the new one, without saying so,
 * and a control that shows its save (`useSave`) needs the refusal.
 */
export function useAgentPrefs(): [AgentPrefs, (patch: Partial<AgentPrefs>) => Promise<void>] {
  const prefs = useAppStore((s) => s.appConfig.agents);
  const update = useAppStore((s) => s.updateAgentPrefs);
  const save = useCallback(
    async (patch: Partial<AgentPrefs>) => {
      const before = useAppStore.getState().appConfig.agents;
      await update({ ...before, ...patch });
      if (useAppStore.getState().appConfig.agents === before) throw new Error("The server did not take the change.");
    },
    [update]
  );
  return [prefs, save];
}
