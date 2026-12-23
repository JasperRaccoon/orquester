import React from "react";
import { Mic, RotateCw, Square, X } from "lucide-react";
import { speechModels } from "@orquester/api";
import { useApi } from "../../../context/orquester-context";
import { useAppStore } from "../../../store/app";
import { openTrackedLayer } from "../../../lib/open-layers";
import { cn } from "../../../lib/cn";
import { isChatTabListenerActive } from "../../../lib/agent-chat-active-tab";
import { captureVoice, microphoneProblem } from "../../../lib/voice/capture";
import { correctTranscript, DEFAULT_VOICE } from "../../../lib/voice/preferences";
import { openSpeechStream } from "../../../lib/voice/stream";
import { shortcutLabelFor } from "./composer-shortcuts";

type Intent = "foreground" | "alternate";
type Phase = "idle" | "setup" | "loading" | "ready" | "starting" | "recording" | "finishing" | "error";
type Status = { phase: Phase; message?: string };

export function useComposerVoice(input: {
  sessionId: string;
  active?: boolean;
  disabled: boolean;
  shell: React.RefObject<HTMLElement>;
  draft: object;
  sendTarget(): string;
  submit(intent: Intent): void;
  accept(text: string, send?: Intent): void;
}) {
  const api = useApi();
  const prefs = useAppStore(s => s.chatPrefs.voice ?? DEFAULT_VOICE);
  const save = useAppStore(s => s.setChatPrefs);
  const [status, setStatus] = React.useState<Status>({ phase: "idle" });
  const phase = status.phase;
  const statusRef = React.useRef(status);
  const latest = React.useRef(input);
  latest.current = input;
  const capture = React.useRef<ReturnType<typeof captureVoice>>();
  const stream = React.useRef<ReturnType<typeof openSpeechStream>>();
  const warm = React.useRef<ReturnType<typeof openSpeechStream>>();
  const frames = React.useRef<Int16Array<ArrayBuffer>[]>([]);
  const send = React.useRef<{ intent: Intent; draft: object; target: string }>();
  const pressed = React.useRef<number>();
  const meter = React.useRef<HTMLCanvasElement>(null);
  const time = React.useRef<HTMLSpanElement>(null);
  const preview = React.useRef<HTMLSpanElement>(null);
  const available = prefs.enabled && typeof api.speechSocketUrl === "function";
  const host = api.transportKind === "unix" ? "this computer" : api.connection?.endpoint || "this server";
  const destination = JSON.stringify([host, prefs.model]);
  const consent = prefs.destination === destination;
  const update = React.useCallback((phase: Phase, message?: string) => {
    statusRef.current = { phase, message };
    setStatus(statusRef.current);
  }, []);
  const close = React.useCallback(() => {
    capture.current?.close();
    stream.current?.close();
    capture.current = undefined;
    stream.current = undefined;
    send.current = undefined;
    pressed.current = undefined;
  }, []);
  const cancel = React.useCallback(() => {
    close();
    frames.current = [];
    update("idle");
  }, [close, update]);

  // Reconnecting replaces the API client even if the server and chat are unchanged.
  // Keep the microphone, audio and pending send tied to their destination.
  React.useLayoutEffect(() => {
    if (statusRef.current.phase !== "idle") cancel();
    return () => {
      warm.current?.close();
      warm.current = undefined;
      close();
      frames.current = [];
    };
  }, [api.connection?.id, api.transportKind, destination, available, input.active, input.disabled, input.sessionId, close, cancel]);

  function failed(message: string, needsDownload?: boolean) {
    close();
    update(needsDownload ? "setup" : "error", message);
  }
  function prepare(download: boolean) {
    const url = api.speechSocketUrl();
    if (!url || stream.current || (warm.current && !download)) return;
    if (download) update("loading", "Preparing voice model…");
    const { model, cpuOnly } = prefs;
    try {
      const connection = openSpeechStream(url, { type: "prepare", model, cpuOnly, download }, [], {
        progress: percent => update("loading", percent < 100 ? `Downloading voice model · ${percent}%` : "Loading voice model…"),
        prepared() {
          if (!download) { warm.current = undefined; return; }
          stream.current = undefined;
          save({ voice: { ...(useAppStore.getState().chatPrefs.voice ?? DEFAULT_VOICE), destination } });
          if (frames.current.length) update("error", "Model ready. Retry your recording.");
          else update("ready", "Model ready. Press the microphone to dictate.");
        },
        error(message) {
          if (!download) warm.current = undefined;
          else failed(message);
        },
        preview() {}, result() {}
      });
      if (download) stream.current = connection;
      else warm.current = connection;
    } catch {
      if (download) failed("Could not connect to the voice server.");
    }
  }
  function start(retry: boolean) {
    const url = api.speechSocketUrl();
    if (!url) return failed("Dictation requires a server connection.");
    if (!retry) {
      const problem = microphoneProblem();
      if (problem) return failed(problem);
    }
    if (!consent) return update("setup");
    const { model, language, filterSilence, cpuOnly } = prefs;
    send.current = undefined;
    update(retry ? "finishing" : "starting");
    try {
      const connect = () => openSpeechStream(url, { type: "start", model, language, filterSilence, cpuOnly }, frames.current, {
        progress() {}, prepared() {}, error: failed,
        preview(text) {
          if (preview.current) {
            preview.current.textContent = text.slice(-180);
            preview.current.scrollLeft = preview.current.scrollWidth;
          }
        },
        result(raw) {
          const text = correctTranscript(raw, prefs.dictionary, prefs.removeFillers);
          const requested = send.current;
          cancel();
          if (!text) return update("error", "No speech heard. Try again.");
          const target = latest.current;
          if (target.disabled || !isChatTabListenerActive(target.active, target.shell.current)) return;
          // A newly arrived approval, question or draft edit was never part of the user's Send.
          const unchanged = requested && requested.draft === target.draft && requested.target === target.sendTarget();
          target.accept(text, unchanged ? requested.intent : undefined);
        }
      });
      if (retry || prefs.streaming) stream.current = connect();
      if (retry) return stream.current!.finish();
      capture.current = captureVoice(prefs.microphone, {
        started: () => update("recording"),
        level(value, seconds) {
          // Repaint just the meter at 20 Hz. No composer or timeline renders per audio frame.
          const canvas = meter.current;
          const ctx = canvas?.getContext("2d");
          if (canvas && ctx) {
            ctx.globalCompositeOperation = "copy";
            ctx.drawImage(canvas, -6, 0);
            ctx.globalCompositeOperation = "source-over";
            ctx.clearRect(canvas.width - 6, 0, 6, canvas.height);
            ctx.fillStyle = "#f87171";
            const height = Math.max(3, value * canvas.height);
            ctx.fillRect(canvas.width - 4, (canvas.height - height) / 2, 3, height);
          }
          if (time.current) time.current.textContent = Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0");
        },
        frame(pcm) { frames.current.push(pcm); stream.current?.pump(); },
        stopped() {
          capture.current = undefined;
          update("finishing");
          try {
            stream.current ??= connect();
            stream.current.finish();
          } catch {
            failed("Could not connect to the voice server.");
          }
        },
        error: failed
      });
    } catch {
      failed("Could not start dictation. Check your microphone and connection.");
    }
  }

  const stop = React.useCallback((intent?: Intent) => {
    if (statusRef.current.phase === "starting") return cancel();
    if (statusRef.current.phase !== "recording") return;
    send.current = intent ? { intent, draft: latest.current.draft, target: latest.current.sendTarget() } : undefined;
    update("finishing");
    capture.current?.stop();
  }, [cancel, update]);
  function toggle() {
    switch (statusRef.current.phase) {
      case "starting": case "recording": return stop();
      case "idle": case "ready": case "error": return start(frames.current.length > 0);
      case "setup": return prepare(true);
    }
  }

  // The keyboard owner starts on keydown. Keyup must finish exactly that recording,
  // even when a modifier is released first or the window loses focus.
  function shortcut() {
    const wasIdle = ["idle", "ready", "error"].includes(statusRef.current.phase);
    toggle();
    if (wasIdle && statusRef.current.phase === "starting") pressed.current = performance.now();
  }
  const visible = phase !== "idle";
  React.useEffect(() => {
    if (!visible) return;
    const layer = openTrackedLayer();
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || !layer.isTopmost() ||
        !isChatTabListenerActive(latest.current.active, latest.current.shell.current)) return;
      event.preventDefault();
      event.stopPropagation();
      cancel();
    };
    const release = (event?: KeyboardEvent) => {
      if (pressed.current === undefined) return;
      if (event && event.code !== "KeyD" && !["d", "shift", "meta", "control"].includes(event.key.toLowerCase())) return;
      const elapsed = performance.now() - pressed.current;
      pressed.current = undefined;
      if (prefs.shortcut === "hold" || (prefs.shortcut === "auto" && (elapsed >= 300 || !event))) stop();
    };
    const blur = () => release();
    const hide = () => { if (document.hidden) stop(); };
    document.addEventListener("keydown", escape, true);
    document.addEventListener("visibilitychange", hide);
    window.addEventListener("keyup", release, true);
    window.addEventListener("blur", blur);
    return () => {
      layer.release();
      document.removeEventListener("keydown", escape, true);
      document.removeEventListener("visibilitychange", hide);
      window.removeEventListener("keyup", release, true);
      window.removeEventListener("blur", blur);
    };
  }, [visible, prefs.shortcut, stop, cancel]);

  const recording = phase === "recording";
  const busy = phase === "finishing" || phase === "loading" || phase === "starting";
  const retry = phase === "error" && frames.current.length > 0;
  const label = recording ? "Stop dictation" : retry ? "Retry transcription"
    : phase === "setup" ? "Set up voice input" : busy ? status.message ?? "Processing dictation" : "Dictate message";
  const model = speechModels[prefs.model];
  const prewarm = () => {
    if (phase === "idle" && consent && !input.disabled && input.active !== false) prepare(false);
  };
  return {
    shortcut, recording,
    waiting: phase === "starting" || phase === "finishing" || retry,
    submit(intent: Intent) {
      if (statusRef.current.phase === "recording") return stop(intent);
      if (["starting", "finishing"].includes(statusRef.current.phase)) return;
      if (statusRef.current.phase === "error" && frames.current.length > 0) return;
      if (statusRef.current.phase !== "idle") cancel();
      input.submit(intent);
    },
    button: available ? (
      <button type="button" data-composer-shortcut="dictate" disabled={input.disabled || busy}
        className={cn("ac-press inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-full text-neutral-300 hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-800 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 disabled:opacity-60 fine:sm:h-8 fine:sm:w-8 coarse:h-10 coarse:w-10", recording && "bg-danger-soft/40 hover:bg-danger-soft/60")}
        title={`${label} (${shortcutLabelFor("dictate")})`} aria-label={label} aria-busy={busy}
        onPointerDown={event => event.preventDefault()} onClick={toggle} onPointerEnter={prewarm} onFocus={prewarm}>
        {recording ? <Square size={15} className="fill-danger-400 text-danger-400" /> :
          busy ? <span className="ac-spin h-4 w-4 rounded-full border border-current border-t-transparent" /> :
          retry ? <RotateCw size={16} /> : <Mic size={17} />}
      </button>
    ) : null,
    notice: available && phase !== "idle" ? (
      <div className="mb-2 flex min-w-0 items-center gap-2 rounded-xl bg-neutral-800/80 px-2.5 py-1.5 text-xs text-neutral-200">
        {phase === "setup" ? <div className="min-w-0 flex-1">
          <div className="font-medium">Dictate with {model.name}</div>
          <div className="mt-1 text-neutral-400 [overflow-wrap:anywhere]">Audio will be transcribed on {host} and discarded. First use downloads {model.mb} MB there. Change the model in Settings → Agent chat.</div>
          <button type="button" onClick={() => prepare(true)} className="ac-press mt-2 rounded-lg bg-neutral-200 px-3 py-1.5 font-medium text-neutral-900 hover:bg-neutral-50 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:py-2.5">Enable dictation</button>
        </div> : recording || phase === "finishing" ?
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2" role="status">
              {recording ? <><span className="h-2 w-2 rounded-full bg-danger-400" /><span ref={time} className="tabular-nums">0:00</span>
                <canvas width={300} height={40} className="h-5 min-w-0 flex-1" ref={meter} aria-label="Microphone level" /></> : "Transcribing…"}
            </div>
            <span className="mt-1 block overflow-hidden whitespace-nowrap text-neutral-400 empty:hidden" dir="auto" ref={preview} />
          </div> :
          <span className="min-w-0 flex-1" role="status">{status.message ?? "Starting microphone…"}</span>}
        {retry && <button type="button" onClick={toggle} className="shrink-0 rounded px-1 font-medium underline underline-offset-2 hover:text-neutral-50 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:py-2">Retry</button>}
        <button type="button" onClick={cancel} aria-label="Dismiss and discard dictation" title="Discard (Esc)" className="ac-press shrink-0 rounded-full p-1.5 hover:bg-neutral-700 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:p-2.5"><X size={15} /></button>
      </div>
    ) : null
  };
}
