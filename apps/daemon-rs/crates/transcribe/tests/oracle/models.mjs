// Tiny GGUF models with the real architectures' metadata and hand-made weights, so that what they say
// is known and does not depend on the CPU's rounding. Written gzipped to tests/golden/.
import { writeFileSync } from "node:fs";
import { gzipSync } from "node:zlib";

const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b; };
const u64 = (n) => { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(n)); return b; };
const str = (s) => { const b = Buffer.from(s); return Buffer.concat([u64(b.length), b]); };
const i32 = (n) => { const b = Buffer.alloc(4); b.writeInt32LE(n); return b; };
const f32 = (n) => { const b = Buffer.alloc(4); b.writeFloatLE(n); return b; };
// A string, a boolean and lists of strings show their type; numbers are uint32 unless wrapped.
const int = (n) => ({ type: 5, body: i32(n) }), float = (n) => ({ type: 6, body: f32(n) });
const list = (type, values, write) => ({ type: 9, body: Buffer.concat([u32(type), u64(values.length), ...values.map(write)]) });
const ints = (v) => list(5, v, i32), floats = (v) => list(6, v, f32);
const typed = (v) => typeof v === "string" ? { type: 8, body: str(v) } : typeof v === "boolean" ? { type: 7, body: Buffer.from([v ? 1 : 0]) } : typeof v === "number" ? { type: 4, body: u32(v) } : Array.isArray(v) ? list(8, v, str) : v;

/** `tensors`: name → [dims in ggml's order, (index) => value]; no function is zeros. */
export function gguf(metadata, tensors) {
  const infos = [], data = [];
  let offset = 0;
  for (const [name, [dims, value]] of Object.entries(tensors)) {
    const values = new Float32Array(dims.reduce((a, b) => a * b, 1));
    if (value) for (let i = 0; i < values.length; i++) values[i] = value(i);
    const bytes = Buffer.from(values.buffer), padded = Buffer.concat([bytes, Buffer.alloc(-bytes.length & 31)]);
    infos.push(str(name), u32(dims.length), ...dims.map(u64), u32(0), u64(offset));
    data.push(padded);
    offset += padded.length;
  }
  const kv = Object.entries(metadata).flatMap(([k, v]) => { const t = typed(v); return [str(k), u32(t.type), t.body]; });
  const head = Buffer.concat([Buffer.from("GGUF"), u32(3), u64(Object.keys(tensors).length), u64(Object.keys(metadata).length), ...kv, ...infos]);
  return Buffer.concat([head, Buffer.alloc(-head.length & 31), ...data]);
}
/** A small repeatable generator. */
const random = (seed) => () => { seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0; return seed / 2 ** 32; };
const general = (arch, name) => ({ "general.architecture": arch, "general.name": name });

/** Silero's network at its real size, wired to answer to the energy of the lowest frequencies. */
export function vad() {
  const channels = [129, 128, 64, 64, 128], centre = (value) => (i) => (i % 3 === 1 ? value : 0), gate = (i) => Math.floor(i / 128);
  const window = (n) => 0.5 - 0.5 * Math.cos((2 * Math.PI * n) / 256);
  const basis = (i) => { const n = i % 256, row = Math.floor(i / 256), k = row % 129; return k < 8 ? window(n) * (row < 129 ? Math.cos : Math.sin)((2 * Math.PI * k * n) / 256) : 0; };
  const tensors = { "frontend.stft_basis": [[256, 258], basis] };
  for (let i = 0; i < 4; i++) {
    tensors[`enc.${i}.conv.weight`] = [[3, channels[i], channels[i + 1]], centre(i === 0 ? 0.01 : 1 / channels[i])];
    tensors[`enc.${i}.conv.bias`] = [[channels[i + 1]]];
  }
  // Gates in PyTorch's order: input open, half forgotten each frame, the cell, output open.
  Object.assign(tensors, {
    "lstm.weight_ih": [[128, 512], (i) => (Math.floor(i / (128 * 128)) === 2 ? 1 / 32 : 0)], "lstm.weight_hh": [[128, 512]], "lstm.bias_ih": [[512], (i) => [3, 0, 0, 3][gate(i)]], "lstm.bias_hh": [[512]],
    "head.weight": [[128], () => 1 / 16], "head.bias": [[1], () => -3]
  });
  return gguf({
    ...general("silero_vad", "Tiny VAD"), "stt.variant": "silero-vad-v6.2", "stt.frontend.sample_rate": 16000, "stt.frontend.n_fft": 256, "stt.frontend.hop_length": 128,
    "stt.vad.frame_samples": 512, "stt.silero_vad.context_samples": 64, "stt.silero_vad.reflect_pad": 64, "stt.silero_vad.encoder_channels": ints(channels),
    "stt.silero_vad.encoder_strides": ints([1, 2, 2, 1]), "stt.silero_vad.lstm_hidden": 128, "stt.capability.streaming": true
  }, tensors);
}

/**
 * Whisper whose layers add nothing, so the token at each position is the one its position embedding
 * points at: `says(position)`. The first three positions follow start, language and task.
 */
export function whisper(says) {
  const D = 64, heads = 2, positions = 64, plain = [..."!\"'(),-.0123456789:?abcdefghijklmnopqrstuvwxyzHS\u00c3\u00b1\u0120\u010a", "\u0120Hello", "\u0120world", "\u0120\u00c3\u00b1u"];
  const special = ["<|endoftext|>", "<|startoftranscript|>", "<|en|>", "<|es|>", "<|translate|>", "<|transcribe|>", "<|startoflm|>", "<|startofprev|>", "<|nospeech|>", "<|notimestamps|>"];
  const tokens = [...plain, ...special, ...Array.from({ length: 1501 }, (_, i) => `<|${(i * 0.02).toFixed(2)}|>`)];
  const id = (t) => { const i = tokens.indexOf(t); if (i < 0) throw new Error(t); return i; };
  const next = random(7), embedding = Float32Array.from({ length: tokens.length * D }, () => (next() < 0.5 ? -1 : 1));
  const one = () => 1, window = (i) => 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / 400);
  const tensors = {
    "frontend.mel_filterbank": [[201, 80], (i) => (Math.floor((i % 201) / 2.5) === Math.floor(i / 201) ? 0.02 : 0)], "frontend.window": [[400], window],
    "enc.conv.0.weight": [[3, 80, D]], "enc.conv.0.bias": [[D]], "enc.conv.1.weight": [[3, D, D]], "enc.conv.1.bias": [[D]], "enc.pos_emb.weight": [[D, 1500]],
    "enc.final_norm.weight": [[D], one], "enc.final_norm.bias": [[D]],
    "dec.token_embd.weight": [[D, tokens.length], (i) => embedding[i]], "dec.pos_emb.weight": [[D, positions], (i) => 8 * embedding[id(says(Math.floor(i / D))) * D + (i % D)]],
    "dec.final_norm.weight": [[D], one], "dec.final_norm.bias": [[D]]
  };
  const attention = (at) => { for (const p of ["q", "k", "v", "out"]) { tensors[`${at}.${p}.weight`] = [[D, D]]; if (p !== "k") tensors[`${at}.${p}.bias`] = [[D]]; } };
  const norm = (at) => { tensors[`${at}.weight`] = [[D], one]; tensors[`${at}.bias`] = [[D]]; };
  for (const [block, parts] of [["enc.blocks.0", [["norm_attn", "attn"]]], ["dec.blocks.0", [["norm_self", "self_attn"], ["norm_cross", "cross_attn"]]]]) {
    for (const [n, a] of parts) { norm(`${block}.${n}`); attention(`${block}.${a}`); }
    norm(`${block}.norm_ffn`);
    Object.assign(tensors, { [`${block}.ffn.fc1.weight`]: [[D, D]], [`${block}.ffn.fc1.bias`]: [[D]], [`${block}.ffn.fc2.weight`]: [[D, D]], [`${block}.ffn.fc2.bias`]: [[D]] });
  }
  const side = (s) => ({ [`stt.whisper.${s}.n_layers`]: 1, [`stt.whisper.${s}.d_model`]: D, [`stt.whisper.${s}.n_heads`]: heads, [`stt.whisper.${s}.ffn_dim`]: D, [`stt.whisper.${s}.activation`]: "gelu" });
  return gguf({
    ...general("whisper", "Tiny Whisper"), "general.languages": ["en", "es"], "stt.variant": "whisper-small", "stt.capability.lang_detect": true, "stt.capability.translate": true,
    "stt.capability.timestamps": true, "stt.translation.target_languages": ["en"], "tokenizer.ggml.model": "gpt2", "tokenizer.ggml.pre": "gpt2",
    "tokenizer.ggml.bos_token_id": id("<|endoftext|>"), "tokenizer.ggml.eos_token_id": id("<|endoftext|>"), "tokenizer.ggml.padding_token_id": id("<|endoftext|>"), "tokenizer.ggml.add_bos_token": false,
    ...side("encoder"), "stt.whisper.encoder.num_mel_bins": 80, "stt.whisper.encoder.max_source_positions": 1500, ...side("decoder"), "stt.whisper.decoder.max_target_positions": positions,
    "stt.whisper.decoder.vocab_size": tokens.length, "stt.whisper.decoder.tie_word_embeddings": true, "stt.whisper.decoder.scale_embedding": false,
    "stt.whisper.decoder_start_token_id": id("<|startoftranscript|>"), "stt.whisper.no_timestamps_token_id": id("<|notimestamps|>"), "stt.whisper.sot_token_id": id("<|startoftranscript|>"),
    "stt.whisper.transcribe_token_id": id("<|transcribe|>"), "stt.whisper.translate_token_id": id("<|translate|>"), "stt.whisper.prev_sot_token_id": id("<|startofprev|>"),
    "stt.whisper.suppress_tokens": ints([id("<|startoflm|>")]), "stt.whisper.begin_suppress_tokens": ints([id("\u0120"), id("<|endoftext|>")]),
    "stt.frontend.type": "mel", "stt.frontend.num_mels": 80, "stt.frontend.sample_rate": 16000, "stt.frontend.n_fft": 400, "stt.frontend.win_length": 400, "stt.frontend.hop_length": 160,
    "stt.frontend.window": "hann_periodic", "stt.frontend.normalize": "whisper_logmel", "stt.frontend.dither": float(0), "stt.frontend.pre_emphasis": float(0), "stt.frontend.f_min": float(0),
    "stt.frontend.f_max": float(8000), "stt.frontend.pad_mode": "reflect", "stt.frontend.center": true, "stt.frontend.mel_norm": "slaney", "stt.frontend.chunk_length": 30,
    "stt.frontend.n_samples": 480000, "stt.frontend.nb_max_frames": 3000, "general.file_type": 0,
    "tokenizer.ggml.tokens": tokens, "tokenizer.ggml.token_type": ints(tokens.map((t) => (/^<\|/.test(t) ? 3 : 1))), "tokenizer.ggml.merges": ["\u0120 h"]
  }, tensors);
}

/**
 * A cache-aware streaming transducer whose encoder says nothing: the predictor hands over the last
 * token, and the joint names the one after it. Every stream says the same sentence, then nothing.
 */
export function transducer() {
  const D = 32, H = 32, layers = 1, tokens = ["<unk>", "<en-US>", "\u2581Hello", "\u2581live", "\u2581w", "\u00f6r", "ld", "."];
  const blank = tokens.length, V = blank + 1, chain = { 2: 3, 3: 4, 4: 5, 5: 6, 6: 7, 7: blank };
  const zeros = (...dims) => [dims], one = () => 1, identity = (n) => (i) => (Math.floor(i / n) === i % n ? 1 : 0);
  const tensors = { "enc.pre_encode.conv.0.weight": zeros(3, 3, 1, 8), "enc.pre_encode.conv.0.bias": zeros(8) };
  for (const n of [2, 5]) Object.assign(tensors, { [`enc.pre_encode.conv.${n}.weight`]: zeros(3, 3, 1, 8), [`enc.pre_encode.conv.${n}.bias`]: zeros(8), [`enc.pre_encode.conv.${n + 1}.weight`]: zeros(1, 1, 8, 8), [`enc.pre_encode.conv.${n + 1}.bias`]: zeros(8) });
  Object.assign(tensors, { "enc.pre_encode.out.weight": zeros(8 * 17, D), "enc.pre_encode.out.bias": zeros(D) });
  const at = "enc.blocks.0";
  for (const n of ["norm_ff1", "norm_attn", "norm_conv", "conv.bn", "norm_ff2", "norm_out"]) { tensors[`${at}.${n}.weight`] = [[D], one]; tensors[`${at}.${n}.bias`] = zeros(D); }
  for (const n of ["ff1", "ff2"]) Object.assign(tensors, { [`${at}.${n}.linear1.weight`]: zeros(D, 2 * D), [`${at}.${n}.linear2.weight`]: zeros(2 * D, D) });
  for (const n of ["q", "k", "v", "out", "pos"]) tensors[`${at}.attn.linear_${n}.weight`] = zeros(D, D);
  Object.assign(tensors, {
    [`${at}.attn.pos_bias_u`]: zeros(D / 2, 2), [`${at}.attn.pos_bias_v`]: zeros(D / 2, 2), [`${at}.conv.pointwise1.weight`]: zeros(1, D, 2 * D), [`${at}.conv.depthwise.weight`]: zeros(9, 1, D), [`${at}.conv.pointwise2.weight`]: zeros(1, D, D),
    "pred.embed.weight": [[H, V], identity(H)], "joint.enc.weight": zeros(D, H), "joint.enc.bias": zeros(H), "joint.pred.weight": [[H, H], identity(H)], "joint.pred.bias": zeros(H),
    "joint.out.weight": [[H, V], (i) => (chain[i % H] === Math.floor(i / H) ? 40 : 0)], "joint.out.bias": [[V], (i) => (i === 2 ? 10 : 0)],
    "prompt.mlp.0.weight": zeros(D + 4, 16), "prompt.mlp.0.bias": zeros(16), "prompt.mlp.2.weight": zeros(16, D), "prompt.mlp.2.bias": zeros(D)
  });
  // Gates in PyTorch's order: input open, forget shut, the cell, output open.
  for (let l = 0; l < 2; l++) Object.assign(tensors, {
    [`pred.lstm.${l}.Wx`]: [[H, 4 * H], (i) => (Math.floor(i / H) - 2 * H === i % H ? 20 : 0)], [`pred.lstm.${l}.Wh`]: zeros(H, 4 * H), [`pred.lstm.${l}.bias`]: [[4 * H], (i) => [20, -20, 0, 20][Math.floor(i / H)]]
  });
  const p = "stt.parakeet", e = `${p}.encoder`;
  return gguf({
    ...general("parakeet", "Tiny Transducer"), "general.languages": ["en-US", "es-ES"], "stt.variant": "nemotron-3.5-asr-streaming-0.6b", "stt.capability.lang_detect": true, "stt.capability.streaming": true,
    [`${p}.head_kind`]: "rnnt", "tokenizer.ggml.model": "bpe", "tokenizer.ggml.unknown_token_id": 0, "tokenizer.ggml.blank_token_id": blank,
    [`${e}.n_layers`]: layers, [`${e}.d_model`]: D, [`${e}.n_heads`]: 2, [`${e}.d_ff`]: 2 * D, [`${e}.conv_kernel`]: 9, [`${e}.subsampling_factor`]: 8, [`${e}.subsampling_channels`]: 8, [`${e}.pos_emb_max_len`]: 5000,
    [`${e}.use_bias`]: false, [`${e}.xscaling`]: false, [`${e}.att_context_left`]: int(56), [`${e}.att_context_right`]: int(13), [`${e}.att_context_style`]: "chunked_limited", [`${e}.conv_context_left`]: int(8), [`${e}.conv_context_right`]: int(0),
    [`${e}.conv_norm_type`]: "layer_norm", [`${e}.att_context_size_choices`]: ints([56, 13, 56, 6, 56, 3, 56, 0]), [`${e}.streaming.pre_encode_cache_size`]: int(9), [`${e}.streaming.drop_extra_pre_encoded`]: int(2), [`${e}.streaming.sampling_frames_first`]: int(1),
    [`${p}.predictor.hidden`]: H, [`${p}.predictor.n_layers`]: 2, [`${p}.predictor.vocab`]: V, [`${p}.joint.hidden`]: H, [`${p}.joint.num_extra_outputs`]: 0, [`${p}.joint.activation`]: "relu",
    [`${p}.prompt.num_prompts`]: 4, [`${p}.prompt.hidden`]: 16, [`${p}.prompt.field`]: "target_lang", [`${p}.prompt.activation`]: "relu", [`${p}.prompt.dictionary.locales`]: ["en-US", "en", "es-ES", "es", "auto"], [`${p}.prompt.dictionary.indices`]: ints([0, 0, 1, 1, 2]), [`${p}.prompt.auto_id`]: 2,
    "stt.frontend.type": "mel", "stt.frontend.num_mels": 128, "stt.frontend.sample_rate": 16000, "stt.frontend.n_fft": 512, "stt.frontend.win_length": 400, "stt.frontend.hop_length": 160, "stt.frontend.window": "hann", "stt.frontend.normalize": "none",
    "stt.frontend.dither": float(0), "stt.frontend.pre_emphasis": float(0.97), "stt.frontend.f_min": float(0), "stt.frontend.f_max": float(8000), "general.file_type": 0,
    "tokenizer.ggml.tokens": [...tokens, "<blank>"], "tokenizer.ggml.scores": floats([...tokens, 0].map(() => 0)), "tokenizer.ggml.token_type": ints([...tokens, 0].map((_, i) => (i === 0 ? 2 : i === 1 || i === blank ? 3 : 1)))
  }, tensors);
}

const sentence = ["<|en|>", "<|transcribe|>", "<|0.00|>", "\u0120Hello", "\u0120world", "\u0120\u00c3\u00b1u", "."];
export const models = {
  vad: vad(),
  whisper: whisper((at) => sentence[at] ?? "<|endoftext|>"),
  transducer: transducer()
};
export const writeModels = (dir) => { for (const [name, bytes] of Object.entries(models)) writeFileSync(new URL(`${name}.gguf.gz`, dir), gzipSync(bytes, { level: 9 })); };
