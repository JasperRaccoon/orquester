// What onnxruntime-node gives for small hand-written models: metadata, results, errors.
// Run: node crates/onnx/tests/oracle/session.mjs
// With ORQUESTER_KG_MODEL_DIR, also the embedding model's own numbers.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(join(here, "../../../../../daemon/package.json"));
const ort = require("onnxruntime-node");
const { Tokenizer } = require("@huggingface/tokenizers");

// The few protobuf messages of onnx.proto needed here.
const varint = (n) => { n = BigInt.asUintN(64, BigInt(n)); const out = []; do { let b = Number(n & 127n); n >>= 7n; if (n) b |= 128; out.push(b); } while (n); return Buffer.from(out); };
const int = (field, n) => Buffer.concat([varint(field << 3), varint(n)]);
const bytes = (field, b) => { b = Buffer.from(b); return Buffer.concat([varint((field << 3) | 2), varint(b.length), b]); };
const message = (...parts) => Buffer.concat(parts.flat());
const shape = (dims) => message(dims.map((d) => bytes(1, typeof d === "string" ? bytes(2, d) : int(1, d))));
const tensorType = (type, dims) => bytes(1, message(int(1, type), bytes(2, shape(dims))));
const value = (name, type) => message(bytes(1, name), bytes(2, type));
const attribute = (name, v) => message(bytes(1, name), typeof v === "number" ? [int(3, v), int(20, 2)] : [bytes(8, message(v.map(varint))), int(20, 7)]);
const node = (op, inputs, outputs, attributes = {}) => message(inputs.map((i) => bytes(1, i)), outputs.map((o) => bytes(2, o)), bytes(3, outputs[0]), bytes(4, op), Object.entries(attributes).map(([k, v]) => bytes(5, attribute(k, v))));
const int64s = (name, dims, data) => message(dims.map((d) => int(1, d)), int(2, 7), bytes(8, name), bytes(9, Buffer.from(BigInt64Array.from(data, BigInt).buffer)));
const model = (graph) => message(int(1, 8), bytes(2, "oracle"), bytes(7, message(graph.nodes.map((n) => bytes(1, n)), bytes(2, "g"), (graph.constants ?? []).map((c) => bytes(5, c)), graph.inputs.map((i) => bytes(11, i)), graph.outputs.map((o) => bytes(12, o)))), bytes(8, message(bytes(1, ""), int(2, 17))));

const TYPES = { float32: 1, uint8: 2, int8: 3, uint16: 4, int16: 5, int32: 6, int64: 7, string: 8, bool: 9, float16: 10, float64: 11, uint32: 12, uint64: 13 };
// Node 24 has Float16Array, whose length the binding reads as 0, so there a float16 input fails.
const ran = Object.entries(TYPES).filter(([t]) => t !== "float16");
const models = {
  // The embedder's inputs and output names; hidden = ids and mask, side by side.
  embed: model({
    nodes: [node("Cast", ["input_ids"], ["a"], { to: 1 }), node("Cast", ["attention_mask"], ["b"], { to: 1 }), node("Unsqueeze", ["a", "axis"], ["a3"]), node("Unsqueeze", ["b", "axis"], ["b3"]), node("Concat", ["a3", "b3"], ["last_hidden_state"], { axis: 2 }), node("Neg", ["input_ids"], ["negated"])],
    constants: [int64s("axis", [1], [2])],
    inputs: [value("input_ids", tensorType(7, ["batch", "sequence"])), value("attention_mask", tensorType(7, ["batch", "sequence"]))],
    outputs: [value("last_hidden_state", tensorType(1, ["batch", "sequence", 2])), value("negated", tensorType(7, ["batch", ""]))]
  }),
  types: model({
    nodes: ran.map(([t]) => node("Identity", [t], [`${t}_out`])),
    inputs: ran.map(([t, id]) => value(t, tensorType(id, ["n"]))),
    outputs: ran.map(([t, id]) => value(`${t}_out`, tensorType(id, ["n"])))
  }),
  half: model({ nodes: [node("Identity", ["x"], ["y"])], inputs: [value("x", tensorType(10, [3]))], outputs: [value("y", tensorType(10, [3]))] }),
  sequence: model({ nodes: [node("SequenceConstruct", ["x", "x"], ["s"])], inputs: [value("x", tensorType(1, [2]))], outputs: [value("s", bytes(4, bytes(1, tensorType(1, [2]))))] }),
  reshape: model({ nodes: [node("Reshape", ["x", "to"], ["y"])], inputs: [value("x", tensorType(1, [2, "n"])), value("to", tensorType(7, [1]))], outputs: [value("y", tensorType(1, ["m"]))] }),
  bfloat: model({ nodes: [node("Identity", ["x"], ["y"])], inputs: [value("x", tensorType(16, [1]))], outputs: [value("y", tensorType(16, [1]))] }),
  scalar: model({ nodes: [node("Neg", ["x"], ["y"])], inputs: [value("x", tensorType(1, []))], outputs: [value("y", tensorType(1, []))] }),
  unknownOp: model({ nodes: [node("Nope", ["x"], ["y"])], inputs: [value("x", tensorType(1, [1]))], outputs: [value("y", tensorType(1, [1]))] }),
  garbage: Buffer.from("not a model"),
  empty: Buffer.alloc(0)
};
const ARRAYS = { float32: Float32Array, uint8: Uint8Array, int8: Int8Array, uint16: Uint16Array, int16: Int16Array, int32: Int32Array, int64: BigInt64Array, bool: Uint8Array, float16: Uint16Array, float64: Float64Array, uint32: Uint32Array, uint64: BigUint64Array };
const tensor = ([type, data, dims]) => new ort.Tensor(type, type === "string" ? data : ARRAYS[type].from(data, /64$/.test(type) && type !== "float64" ? BigInt : undefined), dims);
// float16 as bits; 64-bit integers as strings.
const dump = (t) => [t.type, Array.from(t.type === "float16" ? new Uint16Array(t.data.buffer, t.data.byteOffset, t.data.length) : t.data, (x) => (typeof x === "bigint" ? String(x) : x)), t.dims];
const failure = (e) => `${e.name}: ${e.message}`;

const ids = ["int64", [1, 2, 3, 4, 5, "9223372036854775807"], [2, 3]], mask = ["int64", [1, 1, 1, 1, 0, 0], [2, 3]];
const everything = {
  float32: ["float32", [0, -0.5, 3.4028234663852886e38], [3]], uint8: ["uint8", [0, 7, 255], [3]], int8: ["int8", [-128, 0, 127], [3]], uint16: ["uint16", [0, 1, 65535], [3]], int16: ["int16", [-32768, 0, 32767], [3]],
  int32: ["int32", [-2147483648, 0, 2147483647], [3]], int64: ["int64", ["-9223372036854775808", 0, "9223372036854775807"], [3]], string: ["string", ["", "héllo 🚀", "日本"], [3]], bool: ["bool", [1, 0, 1], [3]],
  float64: ["float64", [5e-324, 0.1, -1e300], [3]], uint32: ["uint32", [0, 1, 4294967295], [3]], uint64: ["uint64", [0, 1, "18446744073709551615"], [3]]
};
const none = Object.fromEntries(Object.keys(everything).map((t) => [t, [t, [], [0]]]));
const runs = [
  ["embed", { input_ids: ids, attention_mask: mask }],
  ["embed", { attention_mask: mask, input_ids: ids, token_type_ids: mask }],
  ["embed", { input_ids: ids, attention_mask: mask }, ["negated"]],
  ["embed", { input_ids: ids, attention_mask: mask }, ["negated", "last_hidden_state"], { tag: "t", logSeverityLevel: 4 }],
  ["embed", { input_ids: ids, attention_mask: mask }, []],
  ["embed", { input_ids: ids, attention_mask: mask }, ["nope"]],
  ["embed", { input_ids: ids }],
  ["embed", {}],
  ["embed", { input_ids: ["int64", [], [0, 3]], attention_mask: ["int64", [], [0, 3]] }],
  ["embed", { input_ids: ["int64", [1, 2], [2]], attention_mask: mask }],
  ["embed", { input_ids: ["int32", [1, 2], [1, 2]], attention_mask: mask }],
  ["embed", { input_ids: ids, attention_mask: ["int64", [1], [1, 1]] }, undefined, { logSeverityLevel: 4 }],
  ["types", everything], ["types", none],
  ["sequence", { x: ["float32", [1, 2], [2]] }],
  ["reshape", { x: ["float32", [1, 2, 3, 4], [2, 2]], to: ["int64", [4], [1]] }],
  ["reshape", { x: ["float32", [1, 2, 3, 4], [2, 2]], to: ["int64", [3], [1]] }, undefined, { logSeverityLevel: 4 }],
  ["reshape", { x: ["float32", [1, 2, 3], [3, 1]], to: ["int64", [3], [1]] }],
  ["scalar", { x: ["float32", [2.5], []] }]
];
const options = { executionProviders: ["cpu"], intraOpNumThreads: 1, interOpNumThreads: 1, graphOptimizationLevel: "all" };
const sessions = {}, loaded = {};
for (const [name, source] of Object.entries(models)) {
  try {
    const s = (sessions[name] = await ort.InferenceSession.create(new Uint8Array(source), options));
    loaded[name] = { inputs: s.inputMetadata, outputs: s.outputMetadata };
  } catch (e) { loaded[name] = { error: failure(e) }; }
}
const results = [];
for (const [name, feeds, fetches, runOptions] of runs) {
  const given = Object.fromEntries(Object.entries(feeds).map(([k, v]) => [k, tensor(v)]));
  const entry = { model: name, feeds: Object.entries(feeds), fetches, options: runOptions };
  try {
    const result = await sessions[name].run(given, ...(fetches ? [fetches, runOptions] : runOptions ? [runOptions] : []));
    results.push({ ...entry, result: Object.entries(result).map(([k, v]) => [k, dump(v)]) });
  } catch (e) { results.push({ ...entry, error: failure(e) }); }
}
const attempt = async (f) => { try { await f(); return null; } catch (e) { return failure(e); } };
const create = (o, source = new Uint8Array(models.scalar)) => attempt(() => ort.InferenceSession.create(source, { logSeverityLevel: 4, ...o }));
const released = await ort.InferenceSession.create(new Uint8Array(models.scalar));
await released.release();
const errors = {
  missingFile: await create({}, "/nonexistent/model.onnx"),
  providers: await create({ executionProviders: ["nope", "neither"] }),
  someProviders: await create({ executionProviders: ["nope", "cpu"] }),
  severity: await create({ extra: { a: { b: "1" } } }),
  extraEmptyKey: await create({ extra: { "": "1" } }),
  extraSpinning: await create({ extra: { session: { intra_op: { allow_spinning: "maybe" } } } }),
  runAfterRelease: await attempt(() => released.run({ x: tensor(["float32", [1], []]) })),
  releaseTwice: await attempt(() => released.release())
};
const constructed = [
  ["int64", [1, 2], [3]], ["float32", [1], [-1]], ["nope", [1], [1]], ["float32", [], [0, 5]], ["string", ["a"], [2]], ["float32", [1, 2], []], ["float32", [1], [1, 1, 1]]
].map((c) => { try { return [c, dump(c[0] === "nope" ? new ort.Tensor("nope", new Uint8Array(1), [1]) : tensor(c))]; } catch (e) { return [c, failure(e)]; } });
const wrongArrays = Object.fromEntries(Object.keys(TYPES).map((t) => { try { new ort.Tensor(t, t === "float32" ? new Uint8Array(1) : new Float32Array(1), [1]); return [t, null]; } catch (e) { return [t, failure(e)]; } }));
writeFileSync(join(here, "../golden/session.json"), JSON.stringify({ models: Object.fromEntries(Object.entries(models).map(([k, v]) => [k, v.toString("hex")])), loaded, runs: results, errors, constructed, wrongArrays }));

const dir = process.env.ORQUESTER_KG_MODEL_DIR && join(process.env.ORQUESTER_KG_MODEL_DIR, "Xenova/multilingual-e5-small");
if (dir && existsSync(join(dir, "onnx/model_quantized.onnx"))) {
  const json = (f) => JSON.parse(readFileSync(join(dir, f), "utf8"));
  const tokenizer = new Tokenizer(json("tokenizer.json"), json("tokenizer_config.json"));
  const session = await ort.InferenceSession.create(join(dir, "onnx/model_quantized.onnx"), options);
  const texts = ["query: how do I revert a commit?", "passage: 你好,世界 — ¿qué tal? 🚀"];
  const out = [];
  for (const text of texts) {
    const ids = tokenizer.encode(text).ids, dims = [1, ids.length], ones = () => new BigInt64Array(ids.length).fill(1n);
    const feeds = { input_ids: new ort.Tensor("int64", BigInt64Array.from(ids, BigInt), dims), attention_mask: new ort.Tensor("int64", ones(), dims) };
    if (session.inputNames.includes("token_type_ids")) feeds.token_type_ids = new ort.Tensor("int64", new BigInt64Array(ids.length), dims);
    const { data, dims: shape } = (await session.run(feeds)).last_hidden_state;
    out.push({ text, ids, shape, first: Array.from(data.slice(0, 32)), sum: data.reduce((a, b) => a + b, 0) });
  }
  writeFileSync(join(here, "../golden/multilingual-e5-small.hidden.json"), JSON.stringify({ inputs: session.inputMetadata, outputs: session.outputMetadata, texts: out }));
}
