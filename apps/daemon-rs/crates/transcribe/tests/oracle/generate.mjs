// What transcribe-cpp gives for the tiny models of models.mjs, its errors, and its struct layouts.
// Run: node crates/transcribe/tests/oracle/generate.mjs
// With ORQUESTER_SPEECH_MODEL_DIR (the files of apps/daemon/src/speech/models.ts, and whisper.cpp's
// samples/jfk.wav) also what the real models say.
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { models, writeModels } from "./models.mjs";

const golden = new URL("../golden/", import.meta.url);
// By path: the package exports neither a CommonJS entry nor its generated constants.
const dist = fileURLToPath(new URL("../../../../../daemon/node_modules/transcribe-cpp/dist", import.meta.url));
const t = await import(pathToFileURL(join(dist, "index.js")));
const generated = await import(pathToFileURL(join(dist, "_generated.js")));
const save = (name, value) => writeFileSync(new URL(name, golden), JSON.stringify(value));
const dir = mkdtempSync(join(tmpdir(), "transcribe-"));
writeModels(golden);
for (const [name, bytes] of Object.entries(models)) writeFileSync(join(dir, `${name}.gguf`), bytes);
writeFileSync(join(dir, "garbage.gguf"), "not a model");
const at = (name) => join(dir, `${name}.gguf`);

save("layout.json", { layouts: generated.STRUCT_LAYOUT, ids: generated.ABI_STRUCT_IDS, constants: Object.fromEntries(Object.entries(generated).filter(([, v]) => typeof v !== "object" && typeof v !== "function")) });

// Timings differ between runs; a transcript inside an error goes with it.
const plain = (v) => JSON.parse(JSON.stringify(v, (k, x) => (k === "timings" ? undefined : x)));
const failure = (e) => ({ error: e.constructor.name, message: e.message.replaceAll(dir, "<dir>"), status: e.status, ...(e.partialResult ? { partial: plain(e.partialResult) } : {}) });
const attempt = async (f) => { try { return plain((await f()) ?? null); } catch (e) { return failure(e); } };
const load = (name, options = {}) => t.TranscribeModel.load(at(name), { backend: "cpu", ...options });
/** The clip the Rust test makes too: silence, a tone, silence. */
const clip = (n) => Float32Array.from({ length: n }, (_, i) => (i >= 8000 && i < 20000 ? Math.sin(i * 0.05) * 0.3 : 0));
const pcm = clip(32000);

const FEATURES = ["initial_prompt", "temperature_fallback", "long_form", "cancellation", "pnc", "itn", "diarization", "vocabulary", "context_prompt", "instruct", "transcript_prefix", "transcript_style"];
const FAMILIES = ["whisper", "moonshine", "parakeet", "parakeet_buffered", "voxtral"];
const info = async (m) => ({
  capabilities: await attempt(() => m.capabilities), roles: m.roles, arch: m.arch, variant: m.variant, backend: m.backend, device: await attempt(() => { const { deviceType, name, kind } = m.device; return { deviceType, name, kind }; }),
  vadInfo: await attempt(() => m.vadInfo), supports: FEATURES.filter((f) => m.supports(f)), accepts: FAMILIES.filter((kind) => m.accepts({ kind })), session: await attempt(() => { m.createSession(); }), vadSession: await attempt(() => { m.createVadSession(); })
});
const out = { info: {}, runs: [], streams: {}, vad: {}, errors: {}, order: {} };
for (const name of Object.keys(models)) out.info[name] = await info(await load(name));
out.info.metadataOnly = await info(await load("whisper", { metadataOnly: true }));

const whisper = { kind: "whisper", initialPrompt: "Hello", conditionOnPrevTokens: true, temperature: 0, temperatureInc: 0.2, compressionRatioThold: 2.4, logprobThold: -1, noSpeechThold: 0.6, maxPrevContextTokens: 10, seed: 3, maxInitialTimestamp: 1 };
for (const [name, options] of [
  ["whisper", {}], ["whisper", { timestamps: "none" }], ["whisper", { timestamps: "none", language: "en" }], ["whisper", { timestamps: "token" }], ["whisper", { language: "xx" }], ["whisper", { task: "translate", targetLanguage: "en" }],
  ["whisper", { task: "translate", targetLanguage: "es" }], ["whisper", { family: whisper }], ["whisper", { keepSpecialTags: true, timestamps: "none" }], ["whisper", { pnc: "off", itn: "on" }], ["whisper", { diarize: "on", transcriptStyle: "clean", vocabulary: ["\u00f1u", "world"] }],
  ["whisper", { language: "e\0n" }], ["whisper", { prefix: "x\0" }], ["whisper", { vocabulary: ["ok", "\0"] }], ["whisper", { family: { kind: "whisper", initialPrompt: "\0" } }], ["whisper", { prefix: "Hello" }], ["whisper", { prompt: "Say it", task: "instruct" }],
  ["whisper", { family: { kind: "parakeet_buffered" } }], ["transducer", { family: { kind: "whisper" } }], 
  ["transducer", {}], ["transducer", { timestamps: "none", language: "en-US" }], ["transducer", { timestamps: "word" }], ["transducer", { language: "fr" }], ["transducer", { specKDrafts: 2 }]
]) out.runs.push({ model: name, options, result: await attempt(async () => (await load(name)).transcribe(pcm, options)) });

const state = (s) => ({ text: s.text, state: s.state, revision: s.revision, lastStatus: s.lastStatus });
async function stream(options, chunk) {
  const m = await load("transducer"), session = m.createSession({ nThreads: 1 }), s = await session.stream(options), steps = [state(s)];
  for (let i = 0; i < pcm.length; i += chunk) steps.push([await s.feed(pcm.subarray(i, i + chunk)), state(s)]);
  steps.push([await s.finalize(), state(s)], s.snapshot, await attempt(() => s.feed(pcm)));
  return steps;
}
out.streams.plain = await attempt(() => stream({ timestamps: "none" }, 8000));
out.streams.right = await attempt(() => stream({ timestamps: "none", language: "en", family: { kind: "parakeet", attContextRight: 3 } }, 2560));
out.streams.stable = await attempt(() => stream({ commitPolicy: "on_finalize", stablePrefixAgreementN: 3 }, 16000));
out.streams.buffered = await attempt(() => stream({ family: { kind: "parakeet_buffered", chunkMs: 560, rightMs: 560 } }, 16000));
out.streams.wrongSlot = await attempt(() => stream({ family: { kind: "whisper" } }, 16000));
out.streams.unsupported = await attempt(async () => (await load("whisper")).createSession().stream());

const detector = (await load("vad")).createVadSession({ nThreads: 1 });
out.vad.run = await detector.run(pcm);
out.vad.options = await detector.run(pcm, { threshold: 0.55, negThreshold: 0.5, minSpeechMs: 32, minSilenceMs: 32, speechPadMs: 0, maxSpeechMs: 320 });
out.vad.stream = [];
for (const n of [500, 100, 0, 4000, 1]) out.vad.stream.push(await detector.streamFeed(pcm.subarray(7000, 7000 + n)));
out.vad.stream.push(await detector.streamFlush(), await detector.streamFeed(pcm.subarray(0, 600)));
await detector.streamReset();
out.vad.stream.push(await detector.streamFeed(pcm.subarray(0, 600)), await detector.streamFlush(), await detector.streamFlush());
out.vad.notFinite = await attempt(() => detector.streamFeed(Float32Array.of(1, NaN)));
out.vad.aborted = await attempt(() => detector.streamFeed(pcm, { signal: AbortSignal.abort() }));
out.vad.empty = await attempt(() => detector.run(new Float32Array(0)));

Object.assign(out.errors, { missing: await attempt(() => load("nope")), garbage: await attempt(() => load("garbage")) });
out.errors.aborted = await attempt(async () => (await load("whisper")).transcribe(pcm, { signal: AbortSignal.abort() }));
out.errors.empty = await attempt(async () => (await load("whisper")).transcribe(new Float32Array(0)));
out.errors.notFinite = await attempt(async () => (await load("whisper")).transcribe(Float32Array.of(NaN, 1)));
{
  const m = await load("whisper"), session = m.createSession();
  session.dispose();
  out.errors.disposedSession = [await attempt(() => session.run(pcm)), await attempt(() => session.limits), await attempt(() => session.dispose())];
  const limits = m.createSession({ kvType: "f32", nCtx: 32 }), detectorOf = await attempt(() => limits.limits);
  out.limits = detectorOf;
  m.dispose();
  out.errors.disposedModel = [await attempt(() => m.capabilities), await attempt(() => m.createSession()), await attempt(() => limits.run(pcm)), await attempt(() => m.dispose())];
}
// Who goes first, what is refused meanwhile, and what a disposal does to calls already asked for.
const settle = (p) => attempt(() => p);
{
  const m = await load("transducer"), a = m.createSession(), b = m.createSession();
  const s = await a.stream({ timestamps: "none" });
  out.order.busy = [await settle(b.run(pcm)), await settle(b.stream()), await settle(a.run(pcm))];
  const feeding = s.feed(pcm);
  await new Promise((r) => setImmediate(r));
  s.reset();
  const after = b.run(pcm, { timestamps: "none" });
  out.order.fedThenReset = [await settle(feeding), await settle(after), s.state, s.text.full, await settle(s.feed(pcm)), await attempt(() => s.snapshot)];
  const s1 = await a.stream(), first = await settle(s1.finalize()), s2 = await a.stream();
  out.order.replaced = [first, await attempt(() => s1.text), await settle(s1.feed(pcm)), s1.reset() ?? null, s2.state];
  const last = s2.feed(pcm), late = b.run(pcm);
  a.dispose();
  out.order.disposed = [await settle(last), await settle(late), await attempt(() => s2.text), await settle(b.run(pcm, { timestamps: "none" }))];
  const running = b.run(pcm, { timestamps: "none" });
  b.dispose();
  out.order.disposedBeforeItsTurn = await settle(running);
  const c = m.createSession(), stillRuns = c.run(pcm, { timestamps: "none" });
  await new Promise((r) => setImmediate(r));
  m.dispose();
  out.order.disposedDuring = await settle(stillRuns);
}
save("results.json", out);
rmSync(dir, { recursive: true });

const real = process.env.ORQUESTER_SPEECH_MODEL_DIR;
const wav = real && join(real, "jfk.wav");
if (wav && existsSync(wav)) {
  const bytes = readFileSync(wav), start = bytes.indexOf("data") + 8;
  const speech = Float32Array.from({ length: (bytes.length - start) >> 1 }, (_, i) => bytes.readInt16LE(start + 2 * i) / 32768);
  const cpu = (name) => t.TranscribeModel.load(join(real, name), { backend: "cpu" }), said = {};
  const vad = (await cpu("silero-vad-v6.2-F32.gguf")).createVadSession({ nThreads: 1 });
  said.vad = await vad.run(speech);
  const small = await cpu("whisper-small-Q8_0.gguf");
  said.small = plain(await small.transcribe(speech, { timestamps: "none", language: "en" }));
  const nemotron = await cpu("nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf"), stream = await nemotron.createSession({ nThreads: 4 }).stream({ timestamps: "none", language: "en" }), texts = [];
  for (let i = 0; i < speech.length; i += 16000) { await stream.feed(speech.subarray(i, i + 16000)); texts.push(stream.text); }
  await stream.finalize();
  said.nemotron = { capabilities: nemotron.capabilities, buffered: nemotron.accepts({ kind: "parakeet_buffered" }), texts, final: stream.text };
  save("real.json", said);
}
process.exit(0);
