import { useCallback } from "react";
import type { AgentPrefs } from "@orquester/config";
import { useAppStore } from "../../store/app";

/**
 * The connected server's agent settings, and a save of some of them that rejects
 * when the server refuses it.
 */
export function useAgentPrefs(): [AgentPrefs, (patch: Partial<AgentPrefs>) => Promise<void>] {
  const prefs = useAppStore((s) => s.appConfig.agents);
  const update = useAppStore((s) => s.updateAgentPrefs);
  const save = useCallback(
    (patch: Partial<AgentPrefs>) => update({ ...useAppStore.getState().appConfig.agents, ...patch }),
    [update]
  );
  return [prefs, save];
}
