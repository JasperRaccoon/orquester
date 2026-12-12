// Adapted from T3 Code's native speech worker (MIT), see LICENSE-T3Code.
// The native library lives only in this killable child, never in the daemon or Electron main.
import { availableParallelism } from "node:os";
import { join } from "node:path";
import { artifactDir, TranscribeModel, type Session, type Stream, type VadSession } from "transcribe-cpp";
import type { SpeechOptions } from "@orquester/api";
import { createSpeechAudio } from "./audio.ts";

export type WorkerRequest =
  | { type: "load"; path: string; vadPath: string; cpuOnly: boolean }
  | ({ type: "start" } & SpeechOptions)
  | { type: "audio"; pcm: Float32Array }
  | { type: "finish" };

const cores = availableParallelism();
const threads = { nThreads: Math.min(8, cores, Math.max(2, Math.floor(cores / 2))) };
let model: TranscribeModel;
let vad: VadSession;
let recording: Awaited<ReturnType<typeof begin>> | undefined;

async function begin(options: SpeechOptions) {
  const caps = model.capabilities;
  const audio = createSpeechAudio({
    frameSamples: 512, filterSilence: options.filterSilence, nativeStreaming: caps.supportsStreaming,
    maxAudioMs: caps.maxAudioMs, longForm: model.supports("long_form")
  });
  const language = options.language === "auto" ? undefined :
    caps.languages.find(tag => tag.toLowerCase().split(/[-_]/)[0] === options.language) ?? options.language;
  const params = { timestamps: "none" as const, ...(language ? { language } : {}) };
  let session: Session | undefined;
  let stream: Stream | undefined;
  const texts: string[] = [];
  let heard = false;
  await vad.streamReset();
  if (caps.supportsStreaming) {
    session = model.createSession(threads);
    const buffered = { kind: "parakeet_buffered" as const, chunkMs: 560, rightMs: 560 };
    stream = await session.stream(model.device.deviceType === "gpu" && model.accepts(buffered)
      ? { ...params, family: buffered } : params);
  }

  async function offline(chunk: Float32Array): Promise<void> {
    const decoder = model.createSession(threads);
    try {
      texts.push((await decoder.run(chunk, params)).text.trim());
    } catch (error) {
      if (!(error instanceof Error) || !["OutputTruncated", "InputTooLong"].includes(error.constructor.name)
        || chunk.length <= 4000) throw error;
      const middle = Math.floor(chunk.length / 2);
      await offline(chunk.subarray(0, middle));
      await offline(chunk.subarray(middle));
    } finally {
      decoder.dispose();
    }
  }

  return async (pcm?: Float32Array) => {
    if (pcm) audio.append(pcm);
    const scores = pcm ? await vad.streamFeed(pcm) : await vad.streamFlush();
    audio.score(scores.firstFrame, scores.probs);
    let preview: string | undefined;
    for (const chunk of audio.take(!pcm)) {
      heard = true;
      if (stream) {
        const update = await stream.feed(chunk);
        if (update.committedChanged || update.tentativeChanged) preview = stream.text.full;
      } else {
        await offline(chunk);
        preview = texts.join(" ");
      }
    }
    if (pcm) return preview;
    if (stream && heard) await stream.finalize();
    const text = stream ? (heard ? stream.text.full : "") : texts.join(" ");
    stream?.reset();
    session?.dispose();
    return text.trim();
  };
}

async function run(message: WorkerRequest) {
  switch (message.type) {
    case "load": {
      if (process.versions.electron && !process.env.TRANSCRIBE_LIBRARY) {
        const dir = artifactDir();
        const unpacked = dir.replace(/\.asar([\\/])/g, ".asar.unpacked$1");
        if (dir !== unpacked) process.env.TRANSCRIBE_LIBRARY = join(unpacked,
          process.platform === "win32" ? "transcribe.dll" : process.platform === "darwin" ? "libtranscribe.dylib" : "libtranscribe.so");
      }
      model = await TranscribeModel.load(message.path, { backend: message.cpuOnly ? "cpu" : "auto" });
      const detector = await TranscribeModel.load(message.vadPath, { backend: "cpu" });
      vad = detector.createVadSession({ nThreads: 1 });
      return model.backend;
    }
    case "start":
      recording = await begin(message);
      return;
    case "audio": return recording!(message.pcm);
    case "finish": {
      const result = await recording!();
      recording = undefined;
      return result;
    }
  }
}

process.on("message", (message: WorkerRequest) => {
  void run(message).then(text => process.send!({ ok: true, text }), () => process.send!({ ok: false }));
});
// Native teardown during inference is unsafe.
process.on("disconnect", () => process.kill(process.pid, "SIGKILL"));
