// Golden ids of @huggingface/tokenizers. Without arguments: tests/golden/tokenizers.json.gz, over the
// small tokenizers built here. With ORQUESTER_KG_MODEL_DIR (a transformers.js `localModelPath`) also
// tests/golden/<model>.ids.json over the real models found there, and tests/golden/<model>.mini.json.gz:
// the real definition with only the vocabulary the corpus can reach, and its ids.
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { CORPUS } from "./corpus.mjs";
const { Tokenizer } = createRequire(new URL("../../../../../daemon/package.json", import.meta.url))("@huggingface/tokenizers");
const golden = (name) => new URL(`../golden/${name}`, import.meta.url);
const gz = (name, value) => writeFileSync(golden(name), gzipSync(JSON.stringify(value), { level: 9 }));

const attempt = (f) => { try { return f(); } catch (e) { return { error: `${e.name}: ${e.message}` }; } };
const clean = (r) => (r.error ? r : r.ids.some((i) => i === undefined) ? { error: "undefined id" } : r);

const added = (id, content, more = {}) => ({ id, content, single_word: false, lstrip: false, rstrip: false, normalized: false, special: true, ...more });
const definition = (more) => ({ version: "1.0", added_tokens: [], normalizer: null, pre_tokenizer: null, post_processor: null, decoder: null, ...more });
// Every character of the corpus is a token of its own, so ids show exactly how the text was cut.
const chars = [...new Set(CORPUS.flatMap((t) => ["NFC", "NFD", "NFKC", "NFKD"].flatMap((f) => [...t.normalize(f), ...t.normalize(f).toLowerCase()])))].sort();
const words = ["[UNK]", "##ing", "##s", "hello", "world", "Hello", "work", "the", "##ed", "un", "##known", "ab", "abc", "\u2581hello", "\u2581world", "\u2581", "\u2581a", "in", "ing", "er", "th", "\u0120the", "\u0120a", "<unk>"];
const vocab = Object.fromEntries([...new Set([...words, ...chars, ...chars.map((c) => "##" + c)])].map((t, i) => [t, i]));
const wordPiece = { type: "WordPiece", unk_token: "[UNK]", continuing_subword_prefix: "##", max_input_chars_per_word: 100, vocab };
const whitespace = { type: "WhitespaceSplit" };
const split = (pattern, more = {}) => ({ type: "Split", pattern, behavior: "Isolated", invert: false, ...more });
const template = {
  type: "TemplateProcessing",
  single: [{ SpecialToken: { id: "[CLS]", type_id: 0 } }, { Sequence: { id: "A", type_id: 0 } }, { SpecialToken: { id: "[SEP]", type_id: 0 } }],
  pair: [{ SpecialToken: { id: "[CLS]", type_id: 0 } }, { Sequence: { id: "A", type_id: 0 } }, { SpecialToken: { id: "[SEP]", type_id: 0 } }, { Sequence: { id: "B", type_id: 1 } }, { SpecialToken: { id: "[SEP]", type_id: 1 } }]
};
const bert = [added(9001, "[CLS]"), added(9002, "[SEP]"), added(9003, "[MASK]", { lstrip: true, rstrip: true })];
const spm = [["<unk>", 0], ["<s>", 0], ["\u2581", -3], ["\u2581hello", -4.5], ["hello", -5], ["\u2581world", -5.25], ["wor", -6], ["ld", -6], ["l", -7], ["d", -7], ["o", -7], ["he", -6], ["h", -8], ["e", -8], ["a", -4], ["b", -4], ["ab", -8], ["ba", -8], ["\u2581a", -7], ["unk", -20], ["<", -9], [">", -9], ["\ud83d\ude80", -9]];
const bpeVocab = Object.fromEntries(["<unk>", "a", "b", "c", "ab", "bc", "abc", "h", "e", "l", "o", "he", "ll", "hell", "hello", "\u0120", "\u0120hello", "w", "r", "d", "o</w>", "hello</w>", "<0xC3>", "<0xA9>", "<0xF0>", "<0x9F>", "<0x9A>", "<0x80>", "\u2581", "aa", "aaa"].map((t, i) => [t, i]));
const merges = ["l l", "h e", "he ll", "hell o", "\u0120 hello", "a b", "b c", "ab c", "a a", "aa a", "hell o</w>"];

const cases = {
  "wordpiece": definition({ pre_tokenizer: whitespace, model: wordPiece, post_processor: template, added_tokens: bert }),
  "bert normalizer": definition({ normalizer: { type: "BertNormalizer", clean_text: true, handle_chinese_chars: true, strip_accents: null, lowercase: true }, pre_tokenizer: { type: "BertPreTokenizer" }, model: wordPiece, added_tokens: bert }),
  "bert cased": definition({ normalizer: { type: "BertNormalizer", clean_text: false, handle_chinese_chars: false, strip_accents: true, lowercase: false }, pre_tokenizer: { type: "BertPreTokenizer" }, model: wordPiece }),
  "bert keeps accents": definition({ normalizer: { type: "BertNormalizer", clean_text: true, handle_chinese_chars: true, strip_accents: false, lowercase: true }, pre_tokenizer: { type: "BertPreTokenizer" }, model: wordPiece }),
  "whitespace": definition({ pre_tokenizer: { type: "Whitespace" }, model: wordPiece }),
  "punctuation": definition({ pre_tokenizer: { type: "Punctuation" }, model: wordPiece }),
  "digits": definition({ pre_tokenizer: { type: "Sequence", pretokenizers: [whitespace, { type: "Digits", individual_digits: false }] }, model: wordPiece }),
  "individual digits": definition({ pre_tokenizer: { type: "Sequence", pretokenizers: [whitespace, { type: "Digits", individual_digits: true }] }, model: wordPiece }),
  "fixed length": definition({ pre_tokenizer: { type: "FixedLength", length: 6 }, normalizer: { type: "Replace", pattern: { Regex: "[^\\x00-\\x7f]" }, content: "" }, model: wordPiece }),
  "added tokens": definition({ normalizer: { type: "Lowercase" }, pre_tokenizer: whitespace, model: wordPiece, added_tokens: [added(1, "[CLS]"), added(2, "HELLO", { special: false, normalized: true }), added(3, "world", { lstrip: true, rstrip: true, special: false, normalized: undefined }), added(4, "<mask>", { lstrip: true }), added(5, "wor"), added(6, ""), added(7, "  ")] }),
  ...Object.fromEntries(["NFC", "NFD", "NFKC", "NFKD", "StripAccents", "Lowercase", "Precompiled"].map((type) => [type, definition({ normalizer: { type }, model: { ...wordPiece, max_input_chars_per_word: 10000 } })])),
  "strip": definition({ normalizer: { type: "Sequence", normalizers: [{ type: "Strip", strip_left: true, strip_right: false }, null, { type: "Prepend", prepend: "ab" }, { type: "Strip", strip_left: false, strip_right: true }] }, model: wordPiece }),
  "strip both": definition({ normalizer: { type: "Strip", strip_left: true, strip_right: true }, model: wordPiece }),
  "replace string": definition({ normalizer: { type: "Replace", pattern: { String: "." }, content: "$&$$[$`]" }, pre_tokenizer: whitespace, model: wordPiece }),
  "replace groups": definition({ normalizer: { type: "Replace", pattern: { Regex: "(\\w)(\\w)" }, content: "$2$1$3$01$<x>" }, pre_tokenizer: whitespace, model: wordPiece }),
  "replace pretokenizer": definition({ pre_tokenizer: { type: "Sequence", pretokenizers: [{ type: "Replace", pattern: { Regex: "\\s+" }, content: " " }, whitespace] }, model: wordPiece }),
  "unknown pattern": definition({ normalizer: { type: "Replace", pattern: {}, content: "x" }, pre_tokenizer: split({}), model: wordPiece }),
  "split string isolated": definition({ pre_tokenizer: split({ String: " " }), model: wordPiece }),
  "split string removed": definition({ pre_tokenizer: split({ String: " " }, { behavior: "Removed" }), model: wordPiece }),
  "split regex removed": definition({ pre_tokenizer: split({ Regex: "(\\s)|[aeiou]" }, { behavior: "Removed" }), model: wordPiece }),
  "split empty matches": definition({ pre_tokenizer: split({ Regex: "x*" }, { behavior: "Removed" }), model: wordPiece }),
  "split empty matches kept": definition({ pre_tokenizer: split({ Regex: "x*" }), model: wordPiece }),
  "split invert": definition({ pre_tokenizer: split({ Regex: "\\w+|\\s?[^\\s\\w]+" }, { invert: true }), model: wordPiece }),
  "gpt4 split": definition({ pre_tokenizer: split({ Regex: "(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\\r\\n\\p{L}\\p{N}]?\\p{L}+|\\p{N}{1,3}| ?[^\\s\\p{L}\\p{N}]+[\\r\\n]*|\\s*[\\r\\n]+|\\s+(?!\\S)|\\s+" }), model: wordPiece }),
  "bloom split": definition({ pre_tokenizer: split({ Regex: " ?[^(\\s|[.,!?\u2026\u3002\uff0c\u3001\u0964\u06d4\u060c])]+" }), model: wordPiece }),
  "oniguruma": definition({ pre_tokenizer: split({ Regex: "\\A\\h+|\\H\\b|[[:alpha:]&&[^aeiou]]+|[\\p{Han}\\p{Hiragana}]++|(?>\\d{,3})\\p{Word}|^.|[[:^punct:]\\W]\\z|\\p{Script=Cyrillic}{2}+|[a-c-]|[]x]" }), model: wordPiece }),
  "oniguruma classes": definition({ pre_tokenizer: split({ Regex: "(?i:[a-f]x|h\\x65|[^b-y])|[^\\W\\d_]{3}|[\\w&&[^\\d]]\\B|\\Z|[\\t \\n]$" }), model: wordPiece }),
  "byte level": definition({ pre_tokenizer: { type: "ByteLevel", add_prefix_space: true, trim_offsets: true, use_regex: true }, model: { type: "BPE", unk_token: "<unk>", vocab: bpeVocab, merges }, post_processor: { type: "ByteLevel" } }),
  "byte level no regex": definition({ pre_tokenizer: { type: "ByteLevel", use_regex: false }, model: { ...wordPiece, max_input_chars_per_word: 10000 } }),
  "byte level ids": definition({ pre_tokenizer: { type: "ByteLevel" }, model: { ...wordPiece, max_input_chars_per_word: 10000 } }),
  "bpe byte fallback": definition({ normalizer: { type: "Sequence", normalizers: [{ type: "Prepend", prepend: "\u2581" }, { type: "Replace", pattern: { String: " " }, content: "\u2581" }] }, model: { type: "BPE", unk_token: "<unk>", fuse_unk: true, byte_fallback: true, vocab: bpeVocab, merges: merges.map((m) => m.split(" ")) } }),
  "bpe suffix": definition({ pre_tokenizer: whitespace, model: { type: "BPE", unk_token: "<unk>", end_of_word_suffix: "</w>", vocab: bpeVocab, merges } }),
  "bpe no unk": definition({ pre_tokenizer: whitespace, model: { type: "BPE", unk_token: null, ignore_merges: true, continuing_subword_suffix: "@@", vocab: { ...bpeVocab, "hell@@": 90, "a@@": 91 }, merges } }),
  "unigram metaspace": definition({ normalizer: { type: "Precompiled", precompiled_charsmap: "" }, pre_tokenizer: { type: "Metaspace", replacement: "\u2581", add_prefix_space: true }, model: { type: "Unigram", unk_id: 0, vocab: spm }, added_tokens: [added(0, "<unk>"), added(1, "<s>")] }),
  "unigram metaspace first": definition({ pre_tokenizer: { type: "Metaspace", replacement: "\u2581", prepend_scheme: "first" }, model: { type: "Unigram", unk_id: 0, vocab: spm }, added_tokens: [added(1, "<s>")] }),
  "unigram metaspace never": definition({ pre_tokenizer: { type: "Metaspace", str_rep: "\u2581\u2581", prepend_scheme: "never" }, model: { unk_id: 0, vocab: spm } }),
  "roberta": definition({ pre_tokenizer: whitespace, model: wordPiece, added_tokens: bert, post_processor: { type: "RobertaProcessing", cls: ["[CLS]", 9001], sep: ["[SEP]", 9002] } }),
  "bert processing": definition({ pre_tokenizer: whitespace, model: wordPiece, added_tokens: bert, post_processor: { type: "Sequence", processors: [{ type: "ByteLevel" }, { type: "BertProcessing", cls: ["[CLS]", 9001], sep: ["[SEP]", 9002] }] } }),
  "legacy": definition({ pre_tokenizer: { type: "Split", pattern: { Regex: "." }, invert: true }, model: { type: "Vocab", vocab } }),
  "no unk id": definition({ pre_tokenizer: whitespace, model: { type: "Unigram", unk_id: null, vocab: spm } })
};
const configs = { "legacy": { unk_token: "[UNK]" }, "split invert": { remove_space: true, do_lowercase_and_remove_accent: true } };

const definitions = Object.entries(cases).map(([name, tokenizer]) => {
  const config = configs[name] ?? {};
  const t = new Tokenizer(tokenizer, config);
  const bare = CORPUS.map((x) => { const r = clean(attempt(() => t.encode(x, { add_special_tokens: false }))); return r.error ?? r.ids; });
  const tokens = name.startsWith("wordpiece") || /bpe|unigram/.test(name) ? CORPUS.map((x) => t.tokenize(x)) : null;
  const pair = clean(attempt(() => t.encode("hello world", { text_pair: "Hello ab", return_token_type_ids: true })));
  const framed = clean(attempt(() => t.encode("hello [MASK] world", { return_token_type_ids: true })));
  // The shared vocabulary is written once; "@vocab" stands for it.
  if (tokenizer.model.vocab === vocab) tokenizer = { ...tokenizer, model: { ...tokenizer.model, vocab: "@vocab" } };
  return { name, tokenizer, config, bare, tokens, pair, framed };
});

const ok = definition({ model: wordPiece });
const errors = [
  [null, {}], [[], {}], ["x", {}], [{}, {}], [{ model: {}, decoder: null }, {}], [ok, null], [ok, []], [{ ...ok, added_tokens: undefined }, {}],
  [{ ...ok, normalizer: { type: "Nope" } }, {}], [{ ...ok, normalizer: {} }, {}], [{ ...ok, normalizer: { type: "Sequence", normalizers: [{ type: "No" }] } }, {}],
  [{ ...ok, pre_tokenizer: { type: "Nope" } }, {}], [{ ...ok, post_processor: { type: "Nope" } }, {}], [{ ...ok, decoder: { type: "Nope" } }, {}], [{ ...ok, decoder: { type: "Sequence", decoders: [{ type: "Fuse" }, { type: "X" }] } }, {}],
  [{ ...ok, model: { type: "Nope" } }, {}], [{ ...ok, model: {} }, {}], [{ ...ok, model: { type: "Unigram", unk_id: 0, vocab: [] } }, {}], [{ ...ok, model: { type: "BPE", vocab: {} } }, {}], [{ ...ok, model: { type: "WordPiece" } }, {}],
  ...["[a", "[]", "[a&&]", "[&&a]", "[a&&b", "[a-\\d]", "[\\d-a]", "[[:nope:]]", "[[:^:]]", "[[.a.]]", "[[=a=]]", "[^a&&[^\\d]]", "(?i:[[:^lower:]])", "[\\", "\ud83d\ude80[b"].map((Regex) => [{ ...ok, normalizer: { type: "Replace", pattern: { Regex }, content: "" } }, {}])
].map(([tokenizer, config]) => ({ tokenizer: tokenizer?.model?.vocab === vocab ? { ...tokenizer, model: { ...wordPiece, vocab: { "[UNK]": 0 } } } : tokenizer, config, error: attempt(() => (new Tokenizer(tokenizer, config), null)).error }));

// Every code point through the character-level functions, as digests of 4096 code points each.
const digests = {};
const maps = { nfc: (s) => s.normalize("NFC"), nfd: (s) => s.normalize("NFD"), nfkc: (s) => s.normalize("NFKC"), nfkd: (s) => s.normalize("NFKD"), lower: (s) => s.toLowerCase(), marks: (s) => s.replace(/\p{M}/gu, ""), space: (s) => s.replace(/\s/g, ""), punctuation: (s) => s.replace(/[\p{P}\u0021-\u002F\u003A-\u0040\u005B-\u0060\u007B-\u007E]/gu, "") };
for (const [name, f] of Object.entries(maps)) {
  digests[name] = [];
  for (let block = 0; block < 0x110000; block += 4096) {
    const hash = createHash("sha256");
    // Between letters, so a mark is seen composing too.
    for (let cp = block; cp < block + 4096; cp++) if (cp < 0xd800 || cp > 0xdfff) hash.update(f(`a${String.fromCodePoint(cp)}\u0301`) + "\n");
    digests[name].push(hash.digest("hex").slice(0, 16));
  }
}
gz("tokenizers.json.gz", { corpus: CORPUS, vocab, definitions, errors, digests });

const dir = process.env.ORQUESTER_KG_MODEL_DIR;
for (const model of ["multilingual-e5-small", "all-MiniLM-L6-v2"]) {
  const at = dir && join(dir, "Xenova", model);
  if (!at || !existsSync(join(at, "tokenizer.json"))) continue;
  const tokenizer = JSON.parse(readFileSync(join(at, "tokenizer.json"), "utf8"));
  const config = JSON.parse(readFileSync(join(at, "tokenizer_config.json"), "utf8"));
  const real = new Tokenizer(tokenizer, config);
  writeFileSync(golden(`${model}.ids.json`), JSON.stringify(CORPUS.map((x) => real.encode(x).ids)));
  // Reachable: a token found anywhere in a normalised corpus text.
  const texts = CORPUS.map((x) => (real.normalizer ? real.normalizer(x) : x)).flatMap((x) => [x, "\u2581" + x.replaceAll(" ", "\u2581")]).join("\u0000");
  const special = new Set(tokenizer.added_tokens.map((t) => t.content));
  const reachable = (t) => special.has(t) || texts.includes(t.startsWith("##") ? t.slice(2) : t);
  const v = tokenizer.model.vocab;
  const kept = Array.isArray(v) ? v.filter(([t]) => reachable(t)) : Object.fromEntries(Object.entries(v).filter(([t]) => reachable(t)));
  // Unknown characters cost the vocabulary's lowest score less ten: keep the entry that sets it.
  if (Array.isArray(v)) { const low = v.reduce((a, b) => (b[1] < a[1] ? b : a)); if (!kept.includes(low)) kept.push(low); }
  const mini = { ...tokenizer, model: { ...tokenizer.model, vocab: kept } };
  if (Array.isArray(v)) mini.added_tokens = tokenizer.added_tokens.map((t) => (t.content === "<mask>" ? { ...t, id: 250001 } : t));
  for (const n of mini.normalizer?.normalizers ?? []) if (n.type === "Precompiled") n.precompiled_charsmap = "";
  const t = new Tokenizer(mini, config);
  gz(`${model}.mini.json.gz`, { tokenizer: mini, config, corpus: CORPUS, ids: CORPUS.map((x) => t.encode(x).ids) });
}
