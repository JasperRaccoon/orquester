import { createHash, randomUUID } from "node:crypto";
import { createReadStream, createWriteStream } from "node:fs";
import { mkdir, rename, rm, stat } from "node:fs/promises";
import { join } from "node:path";
import { pipeline } from "node:stream/promises";
import type { SpeechModel } from "@orquester/api";

// Pinned GGUF artifacts from T3 Code's Handy catalog. Paths and URLs never come from the client.
const models = {
  nemotron: {
    id: "handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf",
    revision: "6d44e540bc31b0de1dbe174a3cea87f53a7f22fb",
    filename: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
    size: 751094240,
    sha256: "b94545b313b3223fda7b2857a52681da813935c2127643d1e9ff0c23d988089c",
  },
  turbo: {
    id: "handy-computer/whisper-large-v3-turbo-gguf",
    revision: "5eaf945c7978e564bae5b28a5b1639dd93c2bfb1",
    filename: "whisper-large-v3-turbo-Q8_0.gguf",
    size: 886381760,
    sha256: "b2e30cc286bc9f3aba4db9099fc7403543497c05ce7100d0d83091ddfd25a183",
  },
  small: {
    id: "handy-computer/whisper-small-gguf",
    revision: "c0214bd34be9296695486f838e0142f900803159",
    filename: "whisper-small-Q8_0.gguf",
    size: 269751136,
    sha256: "9b9c8811bbcc82a7766f0fb0925614bdacb0923b2cc630daeac17108b655b860"
  },
  vad: {
    id: "handy-computer/silero-vad-v6.2-gguf",
    revision: "97bbd75179f535e4708bccdf61e9278b8b60dfc7",
    filename: "silero-vad-v6.2-F32.gguf",
    size: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
  }
};

export class ModelMissing extends Error {}

export async function speechFiles(
  dir: string, model: SpeechModel, signal: AbortSignal, download: boolean,
  progress: (percent: number) => void
) {
  const total = models[model].size + models.vad.size;
  let received = 0;
  let lastPercent = -1;
  async function ensure(file: typeof models.vad) {
    const path = join(dir, file.filename);
    const validSize = (await stat(path).catch(() => null))?.size === file.size;
    if (validSize) {
      const hash = createHash("sha256");
      await pipeline(createReadStream(path), hash, { signal });
      if (hash.digest("hex") === file.sha256) {
        received += file.size;
        return path;
      }
    }
    if (!download) throw new ModelMissing();
    await mkdir(dir, { recursive: true, mode: 0o700 });
    const temp = path + "." + randomUUID() + ".part";
    try {
      const url = `https://huggingface.co/${file.id}/resolve/${file.revision}/${file.filename}`;
      const response = await fetch(url, { signal });
      if (!response.ok || !response.body) {
        await response.body?.cancel();
        throw new Error("Speech model download failed.");
      }
      const hash = createHash("sha256");
      let size = 0;
      async function* verified() {
        for await (const chunk of response.body as unknown as AsyncIterable<Uint8Array>) {
          size += chunk.length;
          if (size > file.size) throw new Error("Oversized speech model.");
          hash.update(chunk);
          const percent = Math.floor((received + size) * 100 / total);
          if (percent !== lastPercent) progress(lastPercent = percent);
          yield chunk;
        }
        if (size !== file.size || hash.digest("hex") !== file.sha256) throw new Error("Invalid speech model.");
        received += size;
      }
      await pipeline(verified(), createWriteStream(temp, { flags: "wx", mode: 0o600 }), { signal });
      await rename(temp, path);
      return path;
    } finally {
      await rm(temp, { force: true });
    }
  }
  return { path: await ensure(models[model]), vadPath: await ensure(models.vad) };
}
