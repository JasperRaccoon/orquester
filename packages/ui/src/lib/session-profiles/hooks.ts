/**
 * Agent Profiles — the React side of `store.ts`: the list and one profile's
 * detail, loaded while connected and refreshed after a reconnect or a change
 * event (either marks them stale).
 *
 * Not imported by the app store (which imports `store.ts` directly), so this
 * module may read the app store without an import cycle.
 */

import { useEffect, useSyncExternalStore } from "react";

import { useApi } from "../../context/orquester-context";
import { useAppStore } from "../../store/app";
import { reconnectWatcher } from "../connection/on-reconnect";
import {
  EMPTY_DETAIL_ENTRY,
  loadSessionProfile,
  loadSessionProfiles,
  markSessionProfilesStale,
  sessionProfilesStore,
  type SessionProfileDetailEntry,
  type SessionProfileListEntry
} from "./store";

const watchConnection = reconnectWatcher(markSessionProfilesStale);

const getSnapshot = () => sessionProfilesStore.getState();

export function useSessionProfilesState() {
  return useSyncExternalStore(sessionProfilesStore.subscribe, getSnapshot, getSnapshot);
}

/** The library: every profile's summary, loaded while connected. */
export function useSessionProfileList(): SessionProfileListEntry {
  const api = useApi();
  const connected = useAppStore((state) => state.connectionStatus === "connected");
  const list = useSessionProfilesState().list;

  useEffect(() => {
    watchConnection();
  }, []);

  useEffect(() => {
    if (!connected) return;
    void loadSessionProfiles(api);
    // `stale` re-runs it after a reconnect or a change event.
  }, [api, connected, list.stale]);

  return list;
}

/** One profile's detail (the editor), loaded while connected; `null` id loads nothing. */
export function useSessionProfileDetail(profileId: string | null): SessionProfileDetailEntry {
  const api = useApi();
  const connected = useAppStore((state) => state.connectionStatus === "connected");
  const entry = useSessionProfilesState().details[profileId ?? ""] ?? EMPTY_DETAIL_ENTRY;

  useEffect(() => {
    watchConnection();
  }, []);

  useEffect(() => {
    if (!connected || profileId === null) return;
    void loadSessionProfile(api, profileId);
  }, [api, connected, profileId, entry.stale]);

  return entry;
}
