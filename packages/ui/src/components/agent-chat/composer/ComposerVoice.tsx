import React from "react";
import { AudioLines, Mic, RotateCw, Square, X } from "lucide-react";
import { speechModels } from "@orquester/api";
import { useSpeechHost } from "../../../hooks/use-speech-host";
import { useAppStore } from "../../../store/app";
import { ActivityPulse } from "../../ui/activity-pulse";
import { Button } from "../../ui/button";
import { COMPOSER_ICON_BUTTON } from "./chip";
import { openTrackedLayer } from "../../../lib/open-layers";
import { cn } from "../../../lib/cn";
import { isComposingKey } from "../../../lib/ime";
import { isChatTabListenerActive } from "../../../lib/agent-chat-active-tab";
import { isAudioFile } from "../../../lib/voice/audio-file";
import {
  dictationPending,
  dictations,
  discardDictation,
  dontSend,
  holdToTalk,
  registerVoiceReceiver,
  sendWhenTranscribed,
  setUpDictation,
  startRecording,
  stopRecording,
  subscribeDictations,
  takeAudioFiles,
  transcribeAgain,
  transcribeAudio,
  warmUpDictation,
  watchDictation,
  type Dictation,
  type SendIntent,
  type VoiceReceiver
} from "../../../lib/voice/dictation";
import { DEFAULT_VOICE } from "../../../lib/voice/preferences";
import { shortcutLabelFor } from "./composer-shortcuts";

/** What this chat is dictating (`lib/voice/dictation.ts` owns it), and the composer that takes the text. */
export function useComposerVoice(input: Pick<VoiceReceiver, "composing" | "sendTarget" | "accept" | "caret"> & {
  sessionId: string;
  active?: boolean;
  disabled: boolean;
  shell: React.RefObject<HTMLElement>;
  submit(intent: SendIntent): void;
  /** Put files in the message as they are. */
  attach(files: readonly File[]): void;
  notify(message: string): void;
}) {
  const { sessionId } = input;
  const prefs = useAppStore(s => s.chatPrefs.voice ?? DEFAULT_VOICE);
  const host = useSpeechHost();
  const available = prefs.enabled && host.reachable;
  const all = React.useSyncExternalStore(subscribeDictations, dictations, dictations);
  const mine = React.useMemo(() => all.filter(dictation => dictation.sessionId === sessionId), [all, sessionId]);
  // What the microphone button and the Escape key are about.
  const spoken = mine.filter(({ files, phase }) => !files && phase !== "done" && phase !== "discarded").at(-1);
  const phase = spoken?.phase;
  const latest = React.useRef(input);
  latest.current = input;
  const visible = (): boolean => !document.hidden && isChatTabListenerActive(latest.current.active, latest.current.shell.current);

  React.useLayoutEffect(() => registerVoiceReceiver(sessionId, {
    composing: () => latest.current.composing(),
    visible,
    sendTarget: () => latest.current.sendTarget(),
    accept: (text, options) => latest.current.accept(text, options),
    caret: () => latest.current.caret()
  }), [sessionId]);

  function toggle() {
    if (!spoken) startRecording(host.id, sessionId);
    else if (phase === "starting" || phase === "recording") stopRecording(spoken.id);
    else if (phase === "setup") setUpDictation(spoken.id);
    else if (phase === "error" && spoken.hasAudio) transcribeAgain(spoken.id);
    else if (phase !== "loading") startRecording(host.id, sessionId);
  }
  // The keyboard owner starts on keydown. Keyup must finish exactly that recording,
  // even when a modifier is released first or the window loses focus.
  function shortcut() {
    if (input.disabled || !available) return;
    toggle();
    const started = dictations().filter(dictation => dictation.sessionId === sessionId).at(-1);
    if (started?.phase === "starting") holdToTalk(started.id);
  }

  // Escape discards what the microphone took: with a moment to undo it, when that was more than a word.
  const escapable = spoken !== undefined && input.active !== false ? spoken.id : undefined;
  React.useEffect(() => {
    if (escapable === undefined) return;
    const layer = openTrackedLayer();
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || isComposingKey(event) || !layer.isTopmost() || !visible()) return;
      event.preventDefault();
      event.stopPropagation();
      discardDictation(escapable);
    };
    document.addEventListener("keydown", escape, true);
    return () => {
      layer.release();
      document.removeEventListener("keydown", escape, true);
    };
  }, [escapable]);

  const recording = phase === "recording";
  const loading = phase === "loading" || phase === "starting";
  const retry = phase === "error" && spoken?.hasAudio === true;
  const label = recording ? "Stop dictation" : retry ? "Retry transcription"
    : phase === "setup" ? "Set up voice input" : loading ? spoken?.message ?? "Starting microphone" : "Dictate message";
  const choosing = mine.some(dictation => dictation.phase === "choosing");
  const prewarm = () => {
    if (!input.disabled && input.active !== false) warmUpDictation(host.id);
  };
  return {
    shortcut, recording,
    waiting: mine.some(dictationPending),
    /** Why a Send does nothing now. */
    blocked: mine.some(({ sends }) => sends) ? "Sends when the transcript is ready"
      : choosing ? "Choose whether to transcribe or attach the audio first" : null,
    submit(intent: SendIntent) {
      if (choosing) return input.notify("Choose whether to transcribe or attach the audio first.");
      if (sendWhenTranscribed(sessionId, intent)) return;
      for (const { id, files, hasAudio, phase } of mine) if (!files && !hasAudio && phase !== "discarded") discardDictation(id);
      input.submit(intent);
    },
    /** Files on their way into the message: the audio among them is asked about, or transcribed, as the user prefers. */
    addFiles(files: readonly File[]) {
      const audio = available && prefs.audioFiles !== "attach" ? files.filter(isAudioFile) : [];
      if (audio.length > 0) takeAudioFiles(host.id, sessionId, audio, prefs.audioFiles === "transcribe");
      input.attach(files.filter(file => !audio.includes(file)));
    },
    /** Absent when nothing can be transcribed. */
    transcribe: available ? (file: File) => takeAudioFiles(host.id, sessionId, [file], true) : undefined,
    button: available ? (
      <button type="button" data-composer-shortcut="dictate" disabled={input.disabled || loading}
        className={cn(COMPOSER_ICON_BUTTON, recording && "bg-danger-soft/50 text-danger can-hover:hover:bg-danger-soft/70 can-hover:hover:text-danger")}
        title={`${label} (${shortcutLabelFor("dictate")})`} aria-label={label} aria-busy={loading}
        onPointerDown={event => event.preventDefault()} onClick={toggle} onPointerEnter={prewarm} onFocus={prewarm}>
        {recording ? <Square size={14} className="fill-current" aria-hidden /> :
          loading ? <span className="ac-spin h-4 w-4 rounded-full border-2 border-current border-t-transparent" /> :
          retry ? <RotateCw size={16} aria-hidden /> : <Mic size={16} aria-hidden />}
      </button>
    ) : null,
    notice: mine.filter(({ phase, unsent }) => phase !== "done" || unsent).map(dictation => (
      <DictationRow key={dictation.id} dictation={dictation} host={host.label} model={prefs.model}
        onAttach={files => { discardDictation(dictation.id); input.attach(files); }} />
    ))
  };
}

/** A recording's clock and level, painted at 20 Hz without rendering the composer. */
export function DictationMeter({ id, preview: withPreview = false, className }: { id: string; preview?: boolean; className?: string }) {
  const meter = React.useRef<HTMLCanvasElement>(null);
  const time = React.useRef<HTMLSpanElement>(null);
  const preview = React.useRef<HTMLSpanElement>(null);
  React.useEffect(() => watchDictation(id, {
    level(value, seconds) {
      if (time.current) time.current.textContent = clock(seconds);
      const canvas = meter.current;
      const ctx = canvas?.getContext("2d");
      if (!canvas || !ctx) return;
      ctx.globalCompositeOperation = "copy";
      ctx.drawImage(canvas, -6, 0);
      ctx.globalCompositeOperation = "source-over";
      ctx.clearRect(canvas.width - 6, 0, 6, canvas.height);
      ctx.fillStyle = getComputedStyle(canvas).color;
      const height = Math.max(3, value * canvas.height);
      ctx.fillRect(canvas.width - 4, (canvas.height - height) / 2, 3, height);
    },
    preview(text) {
      if (!preview.current) return;
      preview.current.textContent = text.slice(-180);
      preview.current.scrollLeft = preview.current.scrollWidth;
    }
  }), [id]);
  return (
    <div className={cn("min-w-0", className)}>
      <div className="flex h-5 items-center gap-2" role="status">
        <span aria-hidden className="h-2 w-2 shrink-0 rounded-full bg-danger" />
        <span ref={time} className="tabular-nums">0:00</span>
        <canvas width={300} height={40} className="h-5 min-w-0 flex-1 text-danger" ref={meter} aria-label="Microphone level" />
      </div>
      {withPreview ? <span className="mt-0.5 block overflow-hidden whitespace-nowrap text-neutral-400 empty:hidden" dir="auto" ref={preview} /> : null}
    </div>
  );
}

const clock = (seconds: number): string => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;

function DictationRow({ dictation, host, model, onAttach }: {
  dictation: Dictation;
  host: string;
  model: keyof typeof speechModels;
  onAttach(files: readonly File[]): void;
}) {
  const { id, phase, files, message, hasAudio, sends } = dictation;
  const names = files?.length === 1 ? files[0].name : files ? `${files.length} audio files` : null;
  const small = { size: "sm", variant: "secondary", type: "button" } as const;
  let body: React.ReactNode;
  let actions: React.ReactNode = null;
  switch (phase) {
    case "setup":
      body = <div className="py-1">
        <div className="text-ui font-medium">{names ? `Transcribe ${names}` : "Dictate"} with {speechModels[model].name}</div>
        <div className="mt-0.5 text-neutral-400 [overflow-wrap:anywhere]">Audio will be transcribed on {host} and discarded. First use downloads {speechModels[model].mb} MB there. Change the model in Settings → Voice.</div>
        <Button {...small} onClick={() => setUpDictation(id)} className="mt-2">Enable dictation</Button>
      </div>;
      break;
    case "recording":
      return <Row onDiscard={() => discardDictation(id)}><DictationMeter id={id} preview className="flex-1" /></Row>;
    case "choosing":
      body = <span className="flex min-w-0 items-center gap-2"><AudioLines size={16} aria-hidden className="shrink-0 text-accent" /><span className="truncate" title={names ?? undefined}>{names}</span></span>;
      actions = <>
        <Button {...small} onClick={() => transcribeAudio(id)}>Transcribe</Button>
        <Button {...small} variant="ghost" onClick={() => onAttach(files ?? [])}>Attach as file</Button>
      </>;
      break;
    case "transcribing":
      body = <span className="flex min-w-0 items-center gap-2" role="status"><ActivityPulse />
        <span className="flex min-w-0 flex-wrap gap-x-2">
          {names ? <span className="max-w-full truncate" title={names}>{names}</span> : null}
          <span className={cn(names && "text-neutral-400")}>{message ?? "Transcribing…"}{sends ? " Sends when ready." : ""}</span>
        </span></span>;
      if (sends) actions = <Button {...small} variant="ghost" onClick={() => dontSend(id)}>Don&apos;t send</Button>;
      break;
    case "discarded":
      body = <span role="status">Dictation discarded</span>;
      actions = <Button {...small} onClick={() => transcribeAgain(id)}>Undo</Button>;
      break;
    case "error":
      body = <span role="alert" className="[overflow-wrap:anywhere]">{names ? `${names}: ` : ""}{message}</span>;
      actions = <>
        {hasAudio ? <Button {...small} onClick={() => transcribeAgain(id)}>Retry</Button> : null}
        {files ? <Button {...small} variant="ghost" onClick={() => onAttach(files)}>Attach as file</Button> : null}
      </>;
      break;
    default:
      body = <span role="status">{message ?? "Starting microphone…"}</span>;
  }
  return <Row onDiscard={() => discardDictation(id)} actions={actions}>{body}</Row>;
}

function Row({ children, actions, onDiscard }: { children: React.ReactNode; actions?: React.ReactNode; onDiscard(): void }) {
  return (
    <div className="mb-1 flex min-w-0 animate-rise items-center gap-2 pl-2 text-xs text-neutral-200 motion-reduce:animate-none">
      <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
        <div className="flex min-h-7 min-w-0 flex-1 basis-40 items-center [&>*]:min-w-0">{children}</div>
        {actions ? <div className="flex items-center gap-1">{actions}</div> : null}
      </div>
      <button type="button" onClick={onDiscard} aria-label="Dismiss" title="Dismiss"
        className={cn(COMPOSER_ICON_BUTTON, "h-7 w-7 self-start rounded-md can-hover:hover:bg-neutral-700")}><X size={14} aria-hidden /></button>
    </div>
  );
}
