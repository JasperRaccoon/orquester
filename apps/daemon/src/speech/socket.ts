import { SPEECH_FRAME_BYTES, SPEECH_MAX_SECONDS, SPEECH_RATE, speechLanguages, speechModels,
  type SpeechEvent, type SpeechModel, type SpeechCommand } from "@orquester/api";
import { z } from "zod";
import type { WebSocket, RawData } from "ws";
import { SpeechBusy, type SpeechEngine } from "./engine.ts";
import { ModelMissing } from "./models.ts";

const model = z.enum(Object.keys(speechModels) as [SpeechModel, ...SpeechModel[]]);
const command = z.discriminatedUnion("type", [
  z.object({ type: z.literal("prepare"), model, cpuOnly: z.boolean(), download: z.boolean() }).strict(),
  z.object({ type: z.literal("start"), model, cpuOnly: z.boolean(), language: z.enum(speechLanguages), filterSilence: z.boolean() }).strict(),
  z.object({ type: z.literal("finish") }).strict()
]);

/** The client may pipeline frames up to the acknowledgement window. Decode and finish in order. */
export function serveSpeech(socket: WebSocket, engine: Pick<SpeechEngine, "prepare" | "start">) {
  const controller = new AbortController();
  const { signal } = controller;
  let timer: NodeJS.Timeout;
  let state: "initial" | "preparing" | "recording" | "finishing" = "initial";
  let recording: Awaited<ReturnType<SpeechEngine["start"]>>;
  let queued = 0;
  let bytes = 0;
  let frames = 0;
  let pending = Promise.resolve();

  function dispose() {
    clearTimeout(timer);
    controller.abort();
  }
  function send(event: SpeechEvent) {
    if (!signal.aborted && socket.readyState === socket.OPEN) socket.send(JSON.stringify(event));
  }
  function end(event: SpeechEvent) {
    if (signal.aborted) return;
    send(event);
    dispose();
    socket.close();
  }
  function arm(ms: number) {
    clearTimeout(timer);
    timer = setTimeout(() => end({ type: "error", message: "Dictation timed out. Try again." }), ms).unref();
  }
  function fail(error: unknown) {
    if (error instanceof ModelMissing) {
      end({ type: "error", needsDownload: true, message: "Download the voice model first." });
    } else if (error instanceof SpeechBusy) {
      end({ type: "error", busy: true, message: "Another dictation is using the model. Try again shortly." });
    } else {
      end({ type: "error", message: state === "preparing" ? "Could not prepare the voice model. Check the server connection and disk space."
          : "Transcription failed. Retry or select CPU in Agent chat settings." });
    }
  }
  async function begin(request: Exclude<SpeechCommand, { type: "finish" }>) {
    if (request.type === "prepare") {
      await engine.prepare(request.model, request.cpuOnly, request.download, signal, percent => {
        arm(120_000);
        send({ type: "progress", percent });
      });
      end({ type: "prepared" });
    } else {
      recording = await engine.start(request, signal);
      if (signal.aborted) return;
      state = "recording";
      arm(30_000);
      send({ type: "ready" });
    }
  }
  function message(raw: RawData, binary: boolean) {
    if (signal.aborted) return;
    const invalid = () => end({ type: "error", message: "Invalid dictation stream." });
    if (!Buffer.isBuffer(raw)) return invalid();
    if (binary) {
      bytes += raw.length;
      if (state !== "recording" || !raw.length || raw.length % 2 || raw.length > SPEECH_FRAME_BYTES ||
          bytes > SPEECH_MAX_SECONDS * SPEECH_RATE * 2 || ++frames > 3200 || ++queued > 16) return invalid();
      arm(120_000);
      pending = pending.then(async () => {
        if (signal.aborted) return;
        const pcm = new Float32Array(raw.length / 2);
        for (let i = 0; i < pcm.length; i++) pcm[i] = raw.readInt16LE(i * 2) / 32768;
        const preview = await recording.feed(pcm);
        if (signal.aborted) return;
        if (--queued === 0 && state === "recording") arm(30_000);
        send({ type: "ack", preview });
      }).catch(fail);
      return;
    }
    if (raw.length > 1024) return invalid();
    let request: SpeechCommand;
    try {
      request = command.parse(JSON.parse(raw.toString()));
    } catch {
      return invalid();
    }
    if (state === "initial" && request.type !== "finish") {
      state = "preparing";
      arm(120_000);
      void begin(request).catch(fail);
    } else if (state === "recording" && request.type === "finish") {
      state = "finishing";
      arm(120_000);
      void pending.then(async () => {
        if (!signal.aborted) end({ type: "result", text: await recording.finish() });
      }).catch(fail);
    } else invalid();
  }

  arm(15_000);
  socket.on("message", message);
  socket.once("close", dispose);
  socket.once("error", dispose);
}
