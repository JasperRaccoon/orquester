import { useLayoutEffect, useMemo } from "react";
import { useApi } from "../context/orquester-context";
import { provideSpeechHost, type SpeechHost } from "../lib/voice/dictation";
import { DEFAULT_VOICE, type VoicePreferences } from "../lib/voice/preferences";
import { useAppStore } from "../store/app";

const voicePrefs = (): VoicePreferences => useAppStore.getState().chatPrefs.voice ?? DEFAULT_VOICE;

/** The connected server as dictations use it: a reconnect replaces the API client, never what they hold. */
export function useSpeechHost(): { id: string; label: string; reachable: boolean } {
  const api = useApi();
  const id = api.connection?.id ?? "local";
  const label = api.transportKind === "unix" ? "this computer" : api.connection?.endpoint || "this server";
  const reachable = typeof api.speechSocketUrl === "function";
  useLayoutEffect(() => {
    const destination = (): string => JSON.stringify([label, voicePrefs().model]);
    provideSpeechHost({
      id,
      url: () => (reachable ? api.speechSocketUrl() : null),
      prefs: voicePrefs,
      agreed: () => voicePrefs().destination === destination(),
      agree: () => useAppStore.getState().setChatPrefs({ voice: { ...voicePrefs(), destination: destination() } })
    } satisfies SpeechHost);
  }, [api, id, label, reachable]);
  return useMemo(() => ({ id, label, reachable }), [id, label, reachable]);
}
