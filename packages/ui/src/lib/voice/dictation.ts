/**
 * Every dictation of this page, from the microphone or an audio file: recording, transcribing and
 * delivering the text to its chat's draft.
 *
 * It lives outside React, so changing tab, project or server, or reconnecting, never costs the user a
 * recording: a composer only shows what its chat has here, and takes the text while it is mounted
 * (`registerVoiceReceiver`). Without one the text goes into the chat's stored draft.
 *
 * The daemon recognizes one recording at a time, so they take turns (`advance`), what is being spoken
 * ahead of any file.
 */

import { SPEECH_RATE } from "@orquester/api";
import { updateThreadDraft } from "../agent-chat/store";
import { listenerSet } from "../listeners";
import { randomId } from "../random-id";
import { readAudioFile } from "./audio-file";
import { captureVoice, microphoneProblem } from "./capture";
import { appendTranscript, correctTranscript, insertTranscript, type VoicePreferences } from "./preferences";
import { clearRecordings, keepRecording, takeLeftRecordings, type KeptRecording } from "./recordings";
import { openSpeechStream, type SpeechProgress } from "./stream";

export type SendIntent = "foreground" | "alternate";

export type DictationPhase =
  /** An audio file whose user has not said yet whether to transcribe or attach it. */
  | "choosing"
  /** The user has not agreed to this server and model, or the model is not there. */
  | "setup" | "loading" | "ready"
  | "starting" | "recording"
  /** Stopped, or a file: waiting its turn, being read or transcribed. */
  | "transcribing"
  | "error"
  /** Thrown away a moment ago: can be taken back. */
  | "discarded"
  /** In the draft: said where the user may not have seen it land. */
  | "done";

export interface Dictation {
  readonly id: string;
  readonly server: string;
  readonly sessionId: string;
  /** What is transcribed, when it is not the microphone. */
  readonly files?: readonly File[];
  readonly phase: DictationPhase;
  readonly message?: string;
  /** There is audio to transcribe (again). */
  readonly hasAudio: boolean;
  /** The user asked to send the message as soon as this is in it. */
  readonly sends: boolean;
  /** Done, but the Send the user asked for was not made. */
  readonly unsent?: boolean;
}

/** A server dictations go to, as the app is connected to it now. */
export interface SpeechHost {
  id: string;
  /** Null while there is no connection. */
  url(): string | null;
  prefs(): VoicePreferences;
  /** The user agreed to send audio to this server and model. */
  agreed(): boolean;
  agree(): void;
}

/** The mounted composer of a chat. */
export interface VoiceReceiver {
  /** The text must not change now: a word is being composed. */
  composing(): boolean;
  /** The user has the chat before them. */
  visible(): boolean;
  /** What a Send would send and to what. A transcript is only sent if it still reads the same. */
  sendTarget(): string;
  accept(text: string, options: { send?: SendIntent; paragraph: boolean }): void;
  /** Where the caret is, for a text that comes once this composer is gone. */
  caret(): { text: string; at: number };
}

interface Live {
  view: Dictation;
  frames: Int16Array<ArrayBuffer>[];
  progress: SpeechProgress;
  capture?: ReturnType<typeof captureVoice>;
  stream?: ReturnType<typeof openSpeechStream>;
  kept?: KeptRecording;
  send?: { intent: SendIntent; target: string };
  /** The connection was what failed: tried again once it is back. */
  lost?: boolean;
  /** Recognizing while speaking failed: the rest is only recorded, and transcribed after the stop. */
  recordOnly?: boolean;
  /** Its transcript, on its way into the draft. */
  text?: string;
  awake?: Promise<WakeLockSentinel | undefined>;
  timer?: ReturnType<typeof setTimeout>;
  preview: string;
  seconds: number;
}

interface Meter {
  level(value: number, seconds: number): void;
  preview(text: string): void;
}

export const RECORDING_MAX_SECONDS = 30 * 60;
/** Less than this is no loss: thrown away without asking. */
const UNDO_FROM_SAMPLES = 2 * SPEECH_RATE;
const UNDO_MS = 12_000;
const COMPOSING_RETRY_MS = 300;
/** A key held longer than this is held to talk. */
const HOLD_MS = 300;

const hosts = new Map<string, SpeechHost>();
const receivers = new Map<string, VoiceReceiver>();
const carets = new Map<string, { text: string; at: number }>();
const meters = new Map<string, Set<Meter>>();
const changes = listenerSet();
let live: Live[] = [];
let views: readonly Dictation[] = [];
/** The one whose turn it is. */
let turn: Live | undefined;
let warm: ReturnType<typeof openSpeechStream> | undefined;

export const subscribeDictations = changes.subscribe;
export const dictations = (): readonly Dictation[] => views;

function emit(): void {
  views = live.map(({ view }) => view);
  watchPage();
  changes.emit();
}

function update(entry: Live, change: Partial<Dictation>): void {
  if (!live.includes(entry)) return;
  entry.view = { ...entry.view, message: undefined, ...change, hasAudio: entry.frames.length > 0, sends: entry.send !== undefined };
  emit();
}

const find = (id: string): Live | undefined => live.find(({ view }) => view.id === id);
const samples = (entry: Live): number => entry.frames.reduce((sum, frame) => sum + frame.length, 0);
const hearing = (entry: Live): boolean => entry.view.phase === "starting" || entry.view.phase === "recording";
/** The user has the chat before them, and its dictations with it. */
export const dictationChatVisible = (sessionId: string): boolean => receivers.get(sessionId)?.visible() ?? false;
/** Its text is still to come. */
export const dictationPending = ({ phase }: Dictation): boolean => phase === "starting" || phase === "recording" || phase === "transcribing";

function add(input: Pick<Dictation, "server" | "sessionId" | "files" | "phase">): Live {
  const entry: Live = {
    view: { ...input, id: randomId(), hasAudio: false, sends: false },
    frames: [], progress: { from: 0, texts: [] }, preview: "", seconds: 0
  };
  live = [...live, entry];
  emit();
  return entry;
}

function close(entry: Live): void {
  clearTimeout(entry.timer);
  entry.capture?.close();
  entry.stream?.close();
  entry.capture = entry.stream = undefined;
  void entry.awake?.then(lock => lock?.release());
  if (turn === entry) turn = undefined;
}

function remove(entry: Live): void {
  close(entry);
  entry.kept?.drop();
  live = live.filter(other => other !== entry);
  meters.delete(entry.view.id);
  emit();
  advance();
}

function fail(entry: Live, message: string, why: { needsDownload?: boolean; lost?: boolean } = {}): void {
  close(entry);
  entry.lost = why.lost;
  entry.send = undefined;
  update(entry, { phase: why.needsDownload ? "setup" : "error", message });
  advance();
}

// ---------------------------------------------------------------------------
// Turns
// ---------------------------------------------------------------------------

/** Give the recognizer to the next one that has something for it. */
function advance(): void {
  const wanting = live.filter(entry => entry.text === undefined && (entry.view.phase === "transcribing" ||
    (entry.view.phase === "recording" && !entry.recordOnly && hosts.get(entry.view.server)?.prefs().streaming)));
  const next = wanting.find(entry => !entry.view.files) ?? wanting[0];
  if (!next || next === turn) return;
  if (turn) {
    // What is being spoken does not wait for a long file, which goes on afterwards from its last part.
    if (!turn.view.files || next.view.files) return;
    turn.stream?.close();
    turn.stream = undefined;
  }
  turn = next;
  void transcribe(next);
}

async function transcribe(entry: Live): Promise<void> {
  const host = hosts.get(entry.view.server);
  if (!host) return failTranscribing(entry, "Dictation requires a server connection.", { lost: true });
  if (!host.agreed()) return failTranscribing(entry, "", { needsDownload: true });
  const file = entry.view.files?.[0];
  if (file && entry.frames.length === 0) {
    try {
      entry.frames = await readAudioFile(file);
    } catch (error) {
      return fail(entry, error instanceof Error ? error.message : "The audio could not be read.");
    }
    if (turn !== entry || entry.stream || entry.view.phase !== "transcribing") return;
  }
  const { model, language, filterSilence, cpuOnly } = host.prefs();
  entry.stream = openSpeechStream(
    () => hosts.get(entry.view.server)?.url() ?? null,
    { type: "start", model, language, filterSilence, cpuOnly }, entry.frames, {
      progress() {}, prepared() {},
      error: (message, why) => failTranscribing(entry, message, why),
      waiting() {
        if (entry.view.phase === "transcribing") update(entry, { message: "Waiting for another transcription on this server…" });
      },
      heard(part) {
        // Some models only start once they have it all: a full bar would say it is over.
        const message = part < 1 && samples(entry) > 30 * SPEECH_RATE ? `Transcribing… ${Math.floor(part * 100)}%` : undefined;
        if (entry.view.phase === "transcribing" && message !== entry.view.message) update(entry, { message });
      },
      preview(text) {
        entry.preview = text;
        meters.get(entry.view.id)?.forEach(meter => meter.preview(text));
      },
      result: text => deliver(entry, text)
    }, entry.progress);
  // The capture still has the last word on its way.
  if (entry.view.phase === "transcribing" && !entry.capture) entry.stream.finish();
}

function failTranscribing(entry: Live, message: string, why?: { needsDownload?: boolean; lost?: boolean }): void {
  if (entry.view.phase !== "recording") return fail(entry, message, why);
  // Never cut the user short for it.
  entry.recordOnly = true;
  entry.stream = undefined;
  turn = undefined;
  advance();
}

// ---------------------------------------------------------------------------
// The text
// ---------------------------------------------------------------------------

function deliver(entry: Live, raw: string): void {
  const { sessionId, server, files } = entry.view;
  const { dictionary, removeFillers } = hosts.get(server)!.prefs();
  const text = correctTranscript(raw, dictionary, removeFillers);
  if (!text) {
    entry.frames = [];
    entry.kept?.drop();
    return fail(entry, files ? "No speech was found in that audio." : "No speech heard. Try again.");
  }
  const receiver = receivers.get(sessionId);
  if (receiver?.composing()) {
    entry.text = raw;
    entry.timer = setTimeout(() => deliver(entry, raw), COMPOSING_RETRY_MS);
    return;
  }
  const paragraph = files !== undefined;
  const requested = entry.send;
  let send: SendIntent | undefined;
  if (receiver) {
    const before = receiver.sendTarget();
    // A newly arrived approval, question or draft edit was never part of the user's Send.
    if (requested?.target === before) send = requested.intent;
    receiver.accept(text, { send, paragraph });
    // The Send of a later one was for this text too.
    const after = send ? undefined : receiver.sendTarget();
    for (const { view, send: later } of live) {
      if (view.sessionId === sessionId && later && later !== requested && later.target === before && after) later.target = after;
    }
  } else {
    const caret = carets.get(sessionId);
    updateThreadDraft(sessionId, draft => {
      const at = caret?.text === draft.text ? caret.at : draft.text.length;
      const next = paragraph ? appendTranscript(draft.text, text) : insertTranscript(draft.text, at, at, text);
      carets.set(sessionId, { text: next.text, at: next.cursor });
      return { ...draft, text: next.text };
    });
  }
  const unsent = requested !== undefined && !send;
  if (send || (receiver?.visible() && !unsent)) return remove(entry);
  close(entry);
  entry.frames = [];
  entry.kept?.drop();
  entry.send = undefined;
  update(entry, { phase: "done", unsent, message: unsent ? "Added to the message, not sent: the chat changed meanwhile." : undefined });
  advance();
}

/** The composer of a chat takes its texts until the returned release. */
export function registerVoiceReceiver(sessionId: string, receiver: VoiceReceiver): () => void {
  receivers.set(sessionId, receiver);
  return () => {
    if (receivers.get(sessionId) !== receiver) return;
    receivers.delete(sessionId);
    carets.set(sessionId, receiver.caret());
  };
}

// ---------------------------------------------------------------------------
// What the user does
// ---------------------------------------------------------------------------

export function provideSpeechHost(host: SpeechHost): void {
  hosts.set(host.id, host);
}

/** Record for a chat. A recording elsewhere stops there, and is transcribed. */
export function startRecording(server: string, sessionId: string): Dictation {
  const host = hosts.get(server);
  for (const other of live.filter(hearing)) stopRecording(other.view.id);
  for (const entry of live) {
    if (entry.view.sessionId === sessionId && !entry.view.files && entry.frames.length === 0 && !dictationPending(entry.view)) remove(entry);
  }
  const entry = add({ server, sessionId, phase: "starting" });
  const problem = host?.url() ? microphoneProblem() : "Dictation requires a server connection.";
  if (!host || problem) fail(entry, problem ?? "");
  else if (!host.agreed()) update(entry, { phase: "setup" });
  else record(entry, host.prefs());
  return entry.view;
}

function record(entry: Live, prefs: VoicePreferences): void {
  const { id, server, sessionId } = entry.view;
  const stopped = (): void => {
    entry.capture = undefined;
    entry.kept?.end();
    update(entry, { phase: "transcribing" });
    if (entry.stream) entry.stream.finish();
    else advance();
  };
  try {
    entry.capture = captureVoice(prefs, {
      started() {
        entry.kept = keepRecording({ id, server, sessionId });
        // A phone that locks itself stops the microphone.
        entry.awake = navigator.wakeLock?.request("screen").catch(() => undefined);
        update(entry, { phase: "recording" });
        advance();
      },
      level(value, seconds) {
        entry.seconds = seconds;
        meters.get(id)?.forEach(meter => meter.level(value, seconds));
      },
      frame(pcm) {
        entry.frames.push(pcm);
        entry.kept?.add(pcm);
        entry.stream?.pump();
      },
      stopped,
      // A microphone that goes away takes nothing of what it heard.
      error: message => entry.frames.length > 0 ? stopped() : fail(entry, message)
    }, RECORDING_MAX_SECONDS);
  } catch {
    fail(entry, "Could not start dictation. Check your microphone and connection.");
  }
}

/** Stop and transcribe; one that has not begun is dropped. */
export function stopRecording(id: string): void {
  const entry = find(id);
  if (entry?.view.phase === "starting") return remove(entry);
  if (entry?.view.phase !== "recording") return;
  void entry.awake?.then(lock => lock?.release());
  update(entry, { phase: "transcribing" });
  entry.capture?.stop();
}

/** The dictation shortcut started it: letting go of the keys may end it. */
export function holdToTalk(id: string): void {
  const since = performance.now();
  const release = (event?: Event): void => {
    const key = event instanceof KeyboardEvent ? event : undefined;
    if (key && key.code !== "KeyD" && !["d", "shift", "meta", "control"].includes(key.key.toLowerCase())) return;
    window.removeEventListener("keyup", release, true);
    window.removeEventListener("blur", release);
    const entry = find(id);
    const mode = entry && hosts.get(entry.view.server)?.prefs().shortcut;
    if (mode === "hold" || (mode === "auto" && (!key || performance.now() - since >= HOLD_MS))) stopRecording(id);
  };
  window.addEventListener("keyup", release, true);
  window.addEventListener("blur", release);
}

/** Send the message once everything on its way to it has arrived. False when nothing is. */
export function sendWhenTranscribed(sessionId: string, intent: SendIntent): boolean {
  const entry = live.filter(({ view }) => view.sessionId === sessionId && dictationPending(view)).at(-1);
  const target = receivers.get(sessionId)?.sendTarget();
  if (!entry || target === undefined || entry.view.phase === "starting") return entry !== undefined;
  entry.send = { intent, target };
  update(entry, { message: entry.view.message });
  if (entry.view.phase === "recording") stopRecording(entry.view.id);
  return true;
}

export function dontSend(id: string): void {
  const entry = find(id);
  if (!entry) return;
  entry.send = undefined;
  update(entry, { message: entry.view.message });
}

/** Audio files the user put in a chat: ask what to do with them, or transcribe them. */
export function takeAudioFiles(server: string, sessionId: string, files: readonly File[], transcribe: boolean): void {
  const entry = add({ server, sessionId, files, phase: "choosing" });
  if (transcribe) transcribeAudio(entry.view.id);
}

/** The user chose Transcribe: one dictation per file, so each can fail and be retried on its own. */
export function transcribeAudio(id: string): void {
  const entry = find(id);
  if (entry?.view.phase !== "choosing") return;
  const { server, sessionId, files = [] } = entry.view;
  live = live.filter(other => other !== entry);
  for (const file of files) add({ server, sessionId, files: [file], phase: "transcribing" });
  advance();
}

/** Go on with one that failed, was thrown away, or waits for the model. */
export function transcribeAgain(id: string): void {
  const entry = find(id);
  if (!entry || (entry.frames.length === 0 && !entry.view.files)) return;
  clearTimeout(entry.timer);
  entry.lost = entry.text = undefined;
  update(entry, { phase: "transcribing" });
  advance();
}

/** Drop one for good, or, when it holds the user's voice, with a moment to take it back. */
export function discardDictation(id: string): void {
  const entry = find(id);
  if (!entry) return;
  if (entry.view.files || entry.view.phase === "discarded" || samples(entry) < UNDO_FROM_SAMPLES) return remove(entry);
  close(entry);
  entry.send = undefined;
  update(entry, { phase: "discarded" });
  entry.timer = setTimeout(() => remove(entry), UNDO_MS);
  advance();
}

/** Download or load the model for a server the user agrees to use; what waited for it goes on. */
export function setUpDictation(id: string): void {
  const entry = find(id);
  const host = entry && hosts.get(entry.view.server);
  if (!entry || !host) return;
  const { model, cpuOnly } = host.prefs();
  warm?.close();
  warm = undefined;
  update(entry, { phase: "loading", message: "Preparing voice model…" });
  entry.stream = openSpeechStream(host.url, { type: "prepare", model, cpuOnly, download: true }, [], {
    progress: percent => update(entry, { phase: "loading", message: percent < 100 ? `Downloading voice model · ${percent}%` : "Loading voice model…" }),
    prepared() {
      entry.stream = undefined;
      host.agree();
      for (const other of live.filter(({ view }) => view.server === entry.view.server && (view.phase === "setup" || view === entry.view))) {
        if (other.frames.length > 0 || other.view.files) update(other, { phase: "transcribing" });
        else update(other, { phase: "ready", message: "Model ready. Press the microphone to dictate." });
      }
      advance();
    },
    error: message => fail(entry, message),
    preview() {}, result() {}
  });
}

/** Load the model ahead of a dictation that is likely to come. */
export function warmUpDictation(server: string): void {
  const host = hosts.get(server);
  if (warm || live.length > 0 || !host?.agreed() || !host.url()) return;
  const { model, cpuOnly } = host.prefs();
  const done = () => { warm = undefined; };
  warm = openSpeechStream(host.url, { type: "prepare", model, cpuOnly, download: false }, [], {
    progress() {}, prepared: done, error: done, preview() {}, result() {}
  });
}

/** Its level and words as they come, which would be too many renders for React. */
export function watchDictation(id: string, meter: Meter): () => void {
  const set = meters.get(id) ?? new Set();
  meters.set(id, set.add(meter));
  const entry = find(id);
  if (entry) {
    meter.level(0, entry.seconds);
    meter.preview(entry.preview);
  }
  return () => { set.delete(meter); };
}

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

let watching = false;
/** Listens only while there is something to lose. */
function watchPage(): void {
  if (typeof document === "undefined" || watching === live.length > 0) return;
  watching = !watching;
  const listen = watching ? "addEventListener" : "removeEventListener";
  document[listen]("visibilitychange", onVisibility);
  window[listen]("online", retryLost);
}

function onVisibility(): void {
  if (!document.hidden) return retryLost();
  // A phone silences the microphone of an app that is not on screen; a computer goes on recording.
  if (window.matchMedia?.("(pointer: coarse)").matches) {
    for (const entry of live.filter(hearing)) stopRecording(entry.view.id);
  }
}

/** The connection is back: what only failed for it goes on by itself. */
export function retryLost(): void {
  for (const entry of live.filter(({ lost }) => lost)) transcribeAgain(entry.view.id);
}

/** What a reload, a crash or the phone cut short is transcribed now, for the chats that are still there. */
export async function recoverRecordings(server: string, hasSession: (sessionId: string) => boolean): Promise<void> {
  for (const { sessionId, frames, kept } of await takeLeftRecordings(server)) {
    if (!hasSession(sessionId)) {
      kept.drop();
      continue;
    }
    const entry = add({ server, sessionId, phase: "transcribing" });
    entry.frames = frames;
    entry.kept = kept;
    update(entry, {});
  }
  advance();
}

/** A closed chat takes no more text. */
export function dropDictations(sessionId: string): void {
  for (const entry of live.filter(({ view }) => view.sessionId === sessionId)) remove(entry);
}

/** The user turned dictation off: nothing listens any more. What was already said is still transcribed. */
export function stopListening(): void {
  warm?.close();
  warm = undefined;
  for (const entry of live) {
    if (hearing(entry)) stopRecording(entry.view.id);
    else if (!entry.view.files && entry.frames.length === 0) remove(entry);
  }
}

/** Signed out: nothing of them stays, here or on the device. */
export function resetDictations(): void {
  warm?.close();
  warm = undefined;
  for (const entry of live) remove(entry);
  carets.clear();
  clearRecordings();
}
