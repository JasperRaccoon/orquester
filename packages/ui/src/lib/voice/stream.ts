import type { SpeechCommand, SpeechEvent } from "@orquester/api";

export interface SpeechCallbacks {
  progress(percent: number): void;
  prepared(): void;
  preview(text: string): void;
  result(text: string): void;
  error(message: string, needsDownload?: boolean): void;
}

/**
 * Keep the original frames in the caller until success so a lost connection can be retried.
 * Only a small window is sent ahead of the decoder, even during a replay or a cold load.
 */
export function openSpeechStream(
  url: string, command: Exclude<SpeechCommand, { type: "finish" }>,
  frames: readonly Int16Array<ArrayBuffer>[], callbacks: SpeechCallbacks
) {
  // A new connection starts a fresh decoder. Replay from frame zero, including acknowledged
  // audio. If the network stays down, continue capturing locally and try again on Stop.
  let connection: ReturnType<typeof connectSpeech> | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let attempts = 0;
  let finished = false;
  let closed = false;

  function lost(message: string) {
    connection = undefined;
    if (closed) return;
    if (command.type === "start") {
      if (attempts < 3) {
        retry = setTimeout(connect, 500 * 2 ** attempts++);
        return;
      }
      if (!finished) return;
    }
    closed = true;
    callbacks.error(message);
  }
  function connect() {
    retry = undefined;
    if (closed) return;
    try {
      connection = connectSpeech(url, command, frames, callbacks, lost);
      if (finished) connection.finish();
    } catch {
      lost("Could not connect to the voice server.");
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
  url: string, command: Exclude<SpeechCommand, { type: "finish" }>,
  frames: readonly Int16Array<ArrayBuffer>[], callbacks: SpeechCallbacks, lost: (message: string) => void
) {
  const socket = new WebSocket(url);
  let ready = false;
  let closed = false;
  let finished = false;
  let finishing = false;
  let sent = 0;
  let pending = 0;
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
  function disconnected(message: string) {
    if (closed) return;
    close();
    lost(message);
  }
  function watch(ms: number) {
    clearTimeout(timer);
    timer = setTimeout(() => disconnected("Voice connection timed out. Try again."), ms);
  }
  function pump() {
    if (!ready || closed || finishing) return;
    while (sent < frames.length && pending < 8) {
      socket.send(frames[sent++]);
      pending++;
    }
    if (finished && sent === frames.length) {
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
        if (typeof event.preview === "string") callbacks.preview(event.preview);
        return pump();
      case "result":
        if (!finishing || typeof event.text !== "string") break;
        close();
        return callbacks.result(event.text);
      case "error":
        // The daemon may still be releasing the previous decoder after a network drop.
        if (event.busy === true && typeof event.message === "string") return disconnected(event.message);
        if (typeof event.message === "string") return failed(event.message, event.needsDownload === true);
    }
    failed("Invalid voice response.");
  };
  return { close, pump, finish() { finished = true; pump(); } };
}
