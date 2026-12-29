import { useAppStore } from "../../store/app";

/**
 * A function that, from its first call on, runs `markStale` whenever the
 * connection comes back: the `/events` stream has no replay, so a change made
 * while it was down is only seen by asking again. A store's readers call it as
 * they mount: before that nothing is loaded that could be stale.
 */
export function reconnectWatcher(markStale: () => void): () => void {
  let watching = false;
  return () => {
    if (watching) return;
    watching = true;
    useAppStore.subscribe((state, previous) => {
      if (state.connectionStatus === "connected" && previous.connectionStatus !== "connected") markStale();
    });
  };
}
