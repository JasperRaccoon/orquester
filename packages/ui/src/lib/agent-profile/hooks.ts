/**
 * Agent profile — the React side of `store.ts`: one agent's snapshot and the
 * overview, loaded while connected and refreshed after a reconnect or a change
 * event (either marks them stale).
 *
 * Not imported by the app store (which imports `store.ts` directly), so this
 * module may read the app store without an import cycle.
 */

import { useEffect, useMemo, useSyncExternalStore } from "react";

import type { AgentProfileAgentId } from "@orquester/api";

import { useApi } from "../../context/orquester-context";
import { useAppStore } from "../../store/app";
import { reconnectWatcher } from "../connection/on-reconnect";
import {
  agentProfileStore,
  EMPTY_AGENT_PROFILE_ENTRY,
  loadAgentProfile,
  loadAgentProfileOverview,
  markAgentProfileStale,
  type AgentProfileEntry,
  type AgentProfileNotice
} from "./store";

interface AgentProfileView {
  entry: AgentProfileEntry;
  notice: AgentProfileNotice | null;
  /** Items of any agent with a change in flight (`agentProfileItemKey`). */
  pending: ReadonlySet<string>;
}

const watchConnection = reconnectWatcher(markAgentProfileStale);

const getSnapshot = () => agentProfileStore.getState();

/** `agent`'s profile, loading it and the overview (read from the store) while connected. */
export function useAgentProfile(agent: AgentProfileAgentId): AgentProfileView {
  const api = useApi();
  const connected = useAppStore((state) => state.connectionStatus === "connected");
  const state = useSyncExternalStore(agentProfileStore.subscribe, getSnapshot, getSnapshot);
  const entry = state.agents[agent] ?? EMPTY_AGENT_PROFILE_ENTRY;
  const overviewStale = state.overview.stale;

  useEffect(() => {
    watchConnection();
  }, []);

  useEffect(() => {
    if (!connected) return;
    void loadAgentProfileOverview(api);
  }, [api, connected, overviewStale]);

  useEffect(() => {
    if (!connected) return;
    void loadAgentProfile(api, agent);
    // `stale` re-runs it after a reconnect or a change event marked it out of date.
  }, [api, connected, agent, entry.stale]);

  return useMemo(
    () => ({
      entry,
      notice: state.notice,
      pending: state.pending
    }),
    [entry, state.notice, state.pending]
  );
}
