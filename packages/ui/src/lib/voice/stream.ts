import { SPEECH_RATE, type SpeechCommand, type SpeechEvent } from "@orquester/api";

export type VoiceFrames = readonly Int16Array<ArrayBuffer>[];

export interface SpeechCallbacks {
  progress(percent: number): void;
  prepared(): void;
  preview(text: string): void;
  /** Of a finished recording, how much has been heard, 0 to 1. */
  heard?(part: number): void;
  /** Another recording has the recognizer; this one goes on as soon as it is free. */
  waiting?(): void;
  result(text: string): void;
  /** `lost`: only the connection failed, so the same audio may go through once it is back. */
  error(message: string, why?: { needsDownload?: boolean; lost?: boolean }): void;
}

/** How far a recording got: the text of `frames` before `from`. Kept by the caller, a retry goes on from there. */
export interface SpeechProgress {
  from: number;
  texts: string[];
}

const BUSY_RETRY_MS = 1500;
const OUTAGE_RETRY_MS = 5000;
/**
 * The daemon hears at most five minutes per connection (`SPEECH_MAX_SECONDS`, 3200 frames), so a longer
 * recording goes in parts: cut at the first pause after four minutes, or anywhere just before the limit.
 */
const PART_SAMPLES = 240 * SPEECH_RATE;
const PART_MAX_SAMPLES = 290 * SPEECH_RATE;
const PART_MAX_FRAMES = 3000;
const PAUSE_FRAMES = 4;

function energy(frame: Int16Array): number {
  let sum = 0;
  for (const sample of frame) sum += sample * sample;
  return sum;
}

/** Tells, frame by frame, where a part has to end. */
function partCutter() {
  let samples = 0;
  let total = 0;
  let count = 0;
  const last: { energy: number; samples: number }[] = [];
  return (frame: Int16Array): boolean => {
    const loud = energy(frame);
    samples += frame.length;
    total += loud;
    count++;
    last.push({ energy: loud, samples: frame.length });
    if (last.length > PAUSE_FRAMES) last.shift();
    if (samples >= PART_MAX_SAMPLES || count >= PART_MAX_FRAMES) return true;
    if (samples < PART_SAMPLES) return false;
    const recent = last.reduce((sum, part) => ({ energy: sum.energy + part.energy, samples: sum.samples + part.samples }));
    // A pause is far quieter than the speech around it, however noisy the room.
    return recent.energy / recent.samples < (total / samples) * 0.02;
  };
}

/**
 * Keep the original frames in the caller until success so a lost connection can be retried.
 * Only a small window is sent ahead of the decoder, even during a replay or a cold load.
 */
export function openSpeechStream(
  url: () => string | null, command: Exclude<SpeechCommand, { type: "finish" }>,
  frames: VoiceFrames, callbacks: SpeechCallbacks, progress: SpeechProgress = { from: 0, texts: [] }
) {
  // A new connection starts a fresh decoder, so it replays its part from the start, including
  // acknowledged audio. While the user records, it keeps trying: the audio is kept meanwhile.
  let connection: ReturnType<typeof connectSpeech> | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let attempts = 0;
  let finished = false;
  let closed = false;

  const written = (last = ""): string => [...progress.texts, last].map(text => text.trim()).filter(Boolean).join(" ");
  function lost(message: string, busy: boolean) {
    connection = undefined;
    if (closed) return;
    if (command.type === "start") {
      if (busy) {
        callbacks.waiting?.();
        retry = setTimeout(connect, BUSY_RETRY_MS);
        return;
      }
      if (attempts < 3 || !finished) {
        retry = setTimeout(connect, attempts < 3 ? 500 * 2 ** attempts++ : OUTAGE_RETRY_MS);
        return;
      }
    }
    closed = true;
    callbacks.error(message, { lost: true });
  }
  function part(text: string, to: number) {
    connection = undefined;
    progress.texts.push(text);
    progress.from = to;
    attempts = 0;
    if (finished && to >= frames.length) {
      closed = true;
      callbacks.result(written());
    } else {
      connect();
    }
  }
  function connect() {
    retry = undefined;
    if (closed) return;
    const address = url();
    if (!address) return lost("Dictation requires a server connection.", false);
    try {
      connection = connectSpeech(address, command, frames, progress.from, {
        ...callbacks,
        preview: text => callbacks.preview(written(text)),
        heard: to => { if (finished && frames.length > 0) callbacks.heard?.(to / frames.length); },
        error(message, needsDownload) {
          closed = true;
          callbacks.error(message, { needsDownload });
        },
        part, lost
      });
      if (finished) connection.finish();
    } catch {
      lost("Could not connect to the voice server.", false);
    }
  }
  connect();
  return {
    close() {
      closed = true;
      clearTimeout(retry);
      connection?.close();
    },
    pump() { connection?.pump(); },
    finish() {
      if (closed || finished) return;
      finished = true;
      attempts = 0;
      if (connection) connection.finish();
      else if (retry === undefined) connect();
    }
  };
}

function connectSpeech(
  url: string, command: Exclude<SpeechCommand, { type: "finish" }>, frames: VoiceFrames, from: number,
  callbacks: {
    progress(percent: number): void;
    prepared(): void;
    preview(text: string): void;
    heard(to: number): void;
    /** The text of the frames from `from` up to `to`. */
    part(text: string, to: number): void;
    error(message: string, needsDownload: boolean): void;
    lost(message: string, busy: boolean): void;
  }
) {
  const socket = new WebSocket(url);
  let ready = false;
  let closed = false;
  let finished = false;
  let finishing = false;
  let sent = from;
  let full = false;
  let pending = 0;
  const endsPart = partCutter();
  let timer: ReturnType<typeof setTimeout>;
  function close() {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    socket.close();
  }
  function failed(message: string, needsDownload = false) {
    if (closed) return;
    close();
    callbacks.error(message, needsDownload);
  }
  function disconnected(message: string, busy = false) {
    if (closed) return;
    close();
    callbacks.lost(message, busy);
  }
  function watch(ms: number) {
    clearTimeout(timer);
    timer = setTimeout(() => disconnected("Voice connection timed out. Try again."), ms);
  }
  function pump() {
    if (!ready || closed || finishing) return;
    while (!full && sent < frames.length && pending < 8) {
      const frame = frames[sent++];
      socket.send(frame);
      pending++;
      full = endsPart(frame);
    }
    if (full || (finished && sent === frames.length)) {
      finishing = true;
      socket.send(JSON.stringify({ type: "finish" } satisfies SpeechCommand));
    }
  }
  watch(15_000);
  socket.onopen = () => {
    if (closed) return;
    watch(130_000);
    socket.send(JSON.stringify(command));
  };
  socket.onclose = socket.onerror = () => disconnected("Voice connection lost. Check your server and retry.");
  socket.onmessage = ({ data }) => {
    if (closed) return;
    watch(130_000);
    let event: SpeechEvent;
    try {
      event = JSON.parse(data);
    } catch {
      return failed("Invalid voice response.");
    }
    switch (event?.type) {
      case "progress":
        if (typeof event.percent === "number") return callbacks.progress(event.percent);
        break;
      case "prepared":
        if (command.type !== "prepare") break;
        close();
        return callbacks.prepared();
      case "ready":
        if (command.type !== "start" || ready) break;
        ready = true;
        return pump();
      case "ack":
        if (pending === 0) break;
        pending--;
        callbacks.heard(sent - pending);
        if (typeof event.preview === "string") callbacks.preview(event.preview);
        return pump();
      case "result":
        if (!finishing || typeof event.text !== "string") break;
        close();
        return callbacks.part(event.text, sent);
      case "error":
        // The daemon may still be releasing the previous decoder after a network drop.
        if (event.busy === true && typeof event.message === "string") return disconnected(event.message, true);
        if (typeof event.message === "string") return failed(event.message, event.needsDownload === true);
    }
    failed("Invalid voice response.");
  };
  return { close, pump, finish() { finished = true; pump(); } };
}
