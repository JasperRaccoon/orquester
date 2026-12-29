import { fork } from "node:child_process";
import { join } from "node:path";
import type { SpeechModel, SpeechOptions } from "@orquester/api";
import { speechFiles } from "./models.ts";
import type { WorkerRequest } from "./worker.ts";

export class SpeechBusy extends Error {}

function createWorker(cpuOnly: boolean) {
  const entry = typeof __dirname === "string" ? join(__dirname, "speech-worker.mjs") : new URL("./worker.ts", import.meta.url);
  const child = fork(entry, [], {
    stdio: ["ignore", "ignore", "ignore", "ipc"], serialization: "advanced", execArgv: [],
    env: { ...process.env, ELECTRON_RUN_AS_NODE: "1", ...(cpuOnly ? { TRANSCRIBE_BACKENDS: "cpu" } : {}) }
  });
  let pending: { resolve(value?: string): void; reject(error: Error): void } | undefined;
  let stopped = false;
  const stop = () => {
    if (stopped) return;
    stopped = true;
    child.kill("SIGKILL");
    pending?.reject(new Error("Speech worker stopped."));
    pending = undefined;
  };
  child.on("error", stop);
  child.on("exit", stop);
  child.on("message", (reply: { ok: boolean; text?: string }) => {
    if (reply.ok) pending?.resolve(reply.text);
    else pending?.reject(new Error("Speech recognition failed."));
    pending = undefined;
  });
  return {
    stop,
    get stopped() { return stopped; },
    async send(request: WorkerRequest) {
      if (stopped || pending) throw new Error("Speech worker unavailable.");
      const timeout = setTimeout(stop, 120_000);
      try {
        return await new Promise<string | undefined>((resolve, reject) => {
          pending = { resolve, reject };
          child.send(request, error => { if (error) stop(); });
        });
      } finally {
        clearTimeout(timeout);
      }
    }
  };
}

/** A single warm model shared by both transports. A recording owns it until finish or disconnect. */
export class SpeechEngine {
  private worker?: ReturnType<typeof createWorker>;
  private key?: string;
  private loading?: Promise<void>;
  private loader?: AbortController;
  /** Who waits for the load: it goes on until the last of them leaves. */
  private readonly waiting = new Set<AbortSignal>();
  private idle?: NodeJS.Timeout;
  private active?: AbortSignal;
  private gpu = false;

  constructor(private readonly dir: string) {}

  shutdown() {
    clearTimeout(this.idle);
    this.loader?.abort();
    this.worker?.stop();
  }

  /** The load in progress was aborted and has not settled yet. */
  private get dying() {
    return this.loader?.signal.aborted ?? false;
  }

  private unloadLater() {
    clearTimeout(this.idle);
    this.idle = setTimeout(() => this.shutdown(), 5 * 60_000).unref();
  }

  private async wait(loading: Promise<void>, signal: AbortSignal) {
    const leave = () => {
      this.waiting.delete(signal);
      if (!this.waiting.size) this.shutdown();
    };
    this.waiting.add(signal);
    signal.addEventListener("abort", leave, { once: true });
    try {
      await loading;
    } finally {
      signal.removeEventListener("abort", leave);
      this.waiting.delete(signal);
    }
  }

  async prepare(model: SpeechModel, cpuOnly: boolean, download: boolean, signal: AbortSignal, progress: (percent: number) => void) {
    // A load that its last waiter left is still ending: the next one starts after it.
    while (this.dying) await this.loading?.catch(() => {});
    signal.throwIfAborted();
    const key = model + ":" + cpuOnly;
    if (this.active && this.active !== signal) throw new SpeechBusy();
    if (this.loading) {
      if (this.key !== key || download) throw new SpeechBusy();
      return this.wait(this.loading, signal);
    }
    if (this.key === key && this.worker && !this.worker.stopped) {
      if (!this.active) this.unloadLater();
      return;
    }
    this.shutdown();
    this.key = key;
    const loader = this.loader = new AbortController();
    const load = async () => {
      const files = await speechFiles(this.dir, model, loader.signal, download, progress);
      // Auto placement can fail during driver initialization. Retry once without GPU drivers.
      for (const cpu of cpuOnly ? [true] : [false, true]) {
        loader.signal.throwIfAborted();
        this.worker = createWorker(cpu);
        try {
          const backend = await this.worker.send({ type: "load", ...files, cpuOnly: cpu });
          this.gpu = !cpu && backend?.toLowerCase() !== "cpu";
          return;
        } catch (error) {
          this.worker.stop();
          if (cpu) throw error;
        }
      }
    };
    this.loading = load().finally(() => {
      this.loader = undefined;
      this.loading = undefined;
    });
    await this.wait(this.loading, signal);
    if (!this.active) this.unloadLater();
  }

  async start(options: SpeechOptions, signal: AbortSignal) {
    if (this.active || (this.loading && !this.dying && this.key !== options.model + ":" + options.cpuOnly)) throw new SpeechBusy();
    signal.throwIfAborted();
    this.active = signal;
    clearTimeout(this.idle);
    const cancel = () => {
      // A load others may wait for too is stopped by the last of them.
      if (!this.loading) this.shutdown();
      this.active = undefined;
    };
    signal.addEventListener("abort", cancel, { once: true });
    const start = { ...options, type: "start" as const };
    const replay: Float32Array[] = [];
    const send = async (request: WorkerRequest) => {
      signal.throwIfAborted();
      try {
        return await this.worker!.send(request);
      } catch (error) {
        if (!this.gpu || signal.aborted) throw error;
        // Restart once on CPU and replay acknowledged frames, preserving the whole utterance.
        this.shutdown();
        await this.prepare(options.model, true, false, signal, () => {});
        this.key = options.model + ":" + options.cpuOnly;
        if (request.type !== "start") await this.worker!.send(start);
        for (const pcm of replay) await this.worker!.send({ type: "audio", pcm });
        return this.worker!.send(request);
      }
    };
    try {
      await this.prepare(options.model, options.cpuOnly, false, signal, () => {});
      await send(start);
    } catch (error) {
      signal.removeEventListener("abort", cancel);
      if (this.active === signal) cancel();
      throw error;
    }
    return {
      feed: async (pcm: Float32Array) => {
        const preview = await send({ type: "audio", pcm });
        if (this.gpu) replay.push(pcm);
        return preview;
      },
      finish: async () => {
        const text = await send({ type: "finish" });
        signal.throwIfAborted();
        signal.removeEventListener("abort", cancel);
        this.active = undefined;
        this.unloadLater();
        return text ?? "";
      }
    };
  }
}
