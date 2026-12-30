import React from "react";
import { Check, CircleAlert, Mic } from "lucide-react";
import { useSpeechHost } from "../../hooks/use-speech-host";
import { subscribeActiveChatTab, activeChatTab } from "../../lib/agent-chat-active-tab";
import { jumpToProject, resolveProjectRef } from "../../lib/session-nav";
import {
  dictationChatVisible,
  dictations,
  discardDictation,
  stopListening,
  stopRecording,
  subscribeDictations,
  transcribeAgain,
  type Dictation
} from "../../lib/voice/dictation";
import { DEFAULT_VOICE } from "../../lib/voice/preferences";
import { useAppStore } from "../../store/app";
import { DictationMeter } from "../agent-chat/composer/ComposerVoice";
import { setMobileSection, useMobileSection } from "../right-rail/mobile-section";
import { ActivityPulse } from "../ui/activity-pulse";
import { Button } from "../ui/button";
import { Toast } from "./Toast";
import { useAutoDismiss } from "./use-auto-dismiss";

/** The dictations of chats that are not on screen; the composer shows the others. */
export const DictationToasts: React.FC = () => {
  useSpeechHost();
  const all = React.useSyncExternalStore(subscribeDictations, dictations, dictations);
  const enabled = useAppStore((state) => (state.chatPrefs.voice ?? DEFAULT_VOICE).enabled);
  React.useEffect(() => {
    if (!enabled) stopListening();
  }, [enabled]);

  // What decides whether a chat is on screen.
  React.useSyncExternalStore(subscribeActiveChatTab, activeChatTab, activeChatTab);
  const section = useMobileSection();
  useAppStore((state) => [state.knowledgeView.open, state.devicesFleetOpen, state.usageViewOpen, state.currentProject?.path].join());
  const [away, setAway] = React.useState<readonly Dictation[]>([]);
  // After the commit: whether a composer is visible is read from the page.
  React.useEffect(() => {
    const elsewhere = (sessionId: string): boolean => section !== null || !dictationChatVisible(sessionId);
    const next = all.filter(({ sessionId, phase, hasAudio, files }) =>
      phase !== "choosing" && phase !== "ready" && (phase !== "setup" || hasAudio || files) && elsewhere(sessionId));
    setAway((shown) => (shown.length === next.length && shown.every((entry, index) => entry === next[index]) ? shown : next));
    // Seen where it landed.
    for (const { id, sessionId, phase, unsent } of all) if (phase === "done" && !unsent && !elsewhere(sessionId)) discardDictation(id);
  });
  return <>{away.map((dictation) => <DictationToast key={dictation.id} dictation={dictation} />)}</>;
};

const DictationToast: React.FC<{ dictation: Dictation }> = ({ dictation }) => {
  const { id, sessionId, phase, files, message, hasAudio } = dictation;
  const session = useAppStore((state) => state.sessions.find((entry) => entry.id === sessionId));
  const [hiddenPhase, setHiddenPhase] = React.useState<string | null>(null);
  const dismiss = React.useCallback(() => discardDictation(id), [id]);
  const hold = useAutoDismiss(phase === "done" ? id : null, dismiss);
  if (hiddenPhase === phase) return null;
  const chat = session?.title ?? "another server";
  const open = session?.projectPath
    ? () => {
        const { workspaces, projects, setSidebarDrawer } = useAppStore.getState();
        jumpToProject({ project: resolveProjectRef(session.projectPath!, workspaces, projects), sessionId });
        setSidebarDrawer(false);
        setMobileSection(null);
      }
    : null;
  const openAside = open ? <Button variant="ghost" size="sm" onClick={open}>Open</Button> : null;
  // The chat still shows it: only the toast goes.
  const hide = () => setHiddenPhase(phase);
  const what = files?.length === 1 ? files[0].name : "Dictation";
  switch (phase) {
    case "starting":
    case "recording":
      return (
        <Toast icon={<Mic size={15} className="text-danger" aria-hidden />} title={`Dictating in ${chat}`}
          action={{ label: "Stop", onClick: () => stopRecording(id) }} aside={openAside}>
          <DictationMeter id={id} className="px-3 pb-2 text-xs text-neutral-200" />
        </Toast>
      );
    case "setup":
      return <Toast icon={<Mic size={15} className="text-warn" aria-hidden />} title={`Set up voice input to transcribe for ${chat}`} message={message}
        action={open ? { label: "Open", onClick: open } : null} onDismiss={hide} />;
    case "loading":
    case "transcribing":
      return <Toast icon={<ActivityPulse />} title={`Transcribing for ${chat}`} message={message ?? (files ? what : null)} aside={openAside} onDismiss={hide} />;
    case "error":
      return (
        <Toast icon={<CircleAlert size={15} className="text-danger" aria-hidden />} title={`${what} not transcribed in ${chat}`} message={message}
          action={hasAudio ? { label: "Retry", onClick: () => transcribeAgain(id) } : null} aside={openAside} onDismiss={hide} />
      );
    case "discarded":
      return <Toast icon={<Mic size={15} className="text-neutral-400" aria-hidden />} title="Dictation discarded"
        action={{ label: "Undo", onClick: () => transcribeAgain(id) }} onDismiss={dismiss} />;
    case "done":
      return <Toast icon={<Check size={15} className="text-accent" aria-hidden />} title={`Transcript ready in ${chat}`} message={message}
        action={open ? { label: "Open", onClick: open } : null} onDismiss={dismiss} hold={hold} />;
    default:
      return null;
  }
};
