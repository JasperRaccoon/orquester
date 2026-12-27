// The texts every tokenizer golden is taken over.
export const CORPUS = [
  "", " ", "   ", "a", "hello", "Hello, world!", "  leading and trailing  ", "tabs\tand\nnewlines\r\nand\u000bvt\u000cff",
  "query: Ranking in ChatGPT", "passage: How Cloudflare got cited by AI answer engines like Perplexity and Gemini",
  "query: Cómo aparecer en las respuestas de ChatGPT", "¿Qué tal? ¡Muy bien! El niño comió piñas — 50% más…",
  "Las páginas de alternativas convierten bien. Write one per competitor, with honest comparison tables.",
  "don't can't I'm we've they're he'd she'll it's n't o'clock", "snake_case camelCase kebab-case SCREAMING_CASE v1.2.3-beta+build",
  "const v1 = items.filter((x) => x.id !== 1).map((x) => ({ ...x, rank: x.rank * 2 }));",
  "https://example.com/path?query=1&other=%20#frag user@example.com @handle #hashtag",
  "0 1 12 123 1234 3.14159 1,000,000 0x1F 1e-9 ½ ¼ ² ³ ① Ⅷ ٣ ३", "付费墙测试显示年度订阅的转化率更高。我们在抖音上投放广告，并优化了落地页。",
  "ペイウォールのテストでは年間プランの転換率が高かった。TikTokで広告を出し、ﾊﾝｶｸ ｶﾞ", "한국어 텍스트도 있습니다. 가각힣", "Привет, как дела? ЁЖ ё й", "Γειά σου Κόσμε ΣΑΣ ΟΔΥΣΣΕΥΣ ς",
  "مرحبا بالعالم، كيف حالك؟ ﷺ ﻻ", "שָׁלוֹם עולם", "नमस्ते दुनिया क्षत्रिय", "ภาษาไทยไม่มีช่องว่าง", "Tiếng Việt có nhiều dấu ở ữ ậ", "İstanbul ıIiİ DIŞ",
  "∑∫∂√∞≈≠≤≥±×÷∆∇∈∉∩∪⊂⊃⊆⊇∧∨¬⇒⇔∀∃", "🚀🔥💯 Launch day! 🎉🎉🎉 👉 link in bio 🙏✨😂🤣❤️👍", "👨‍👩‍👧‍👦 family 🇪🇸 flag 👍🏽 skin 1️⃣",
  "e\u0301 vs é, n\u0303 vs ñ, A\u030a vs Å vs \u212b, ﬁ ﬂ ﬃ ligatures", "ｆｕｌｌｗｉｄｔｈ ＡＢＣ １２３ ！？～ tilde ～ and ~", "a～b～～c ﬁ～ﬁ",
  "zero\u200bwidth\u200cjoin\u200dner\u2060word\ufeffbom soft\u00adhyphen", "nb\u00a0space en\u2002em\u2003thin\u2009hair\u200anarrow\u202fmath\u205fideo\u3000end", "nel\u0085x ls\u2028y ps\u2029z ogham\u1680w",
  "control\u0001\u0002\u0007\u0008\u001b[31mred\u001b[0m\u007fdel\u008f\u009f", "nul\u0000byte", "replacement \ufffd char", "private \ue000 use \u{f0000}", "lower one eighth ▁ block ▁▁ here", "▁hello ▁ world",
  "<s>", "</s>", "<mask>", "hello <mask> world", "hello<mask>world", "  <mask>  ", "<s>hello</s>", "[CLS] hello [SEP] [MASK] [UNK] [PAD]", "<unk> <pad> <s", "a<unk>b", "<<s>>",
  "word".repeat(60), "x".repeat(101), "x".repeat(100), "é".repeat(100), "🚀".repeat(101), "ab ".repeat(200), "a  b   c    d", "  double  spaces  \n\n  lines  ",
  "“smart” ‘quotes’ «guillemets» „low“ – — ― … ‼ ⁇ ⁈", "```rust\nfn main() { println!(\"{}\", 1); }\n```", "| a | b |\n|---|---|\n| 1 | 2 |", "C:\\Users\\x\\file.txt \\n \\\\", "$100 €50 £20 ¥1000 ₿1 ₽",
  "\u{1d400}\u{1d7d8} math bold", "\u{20000}\u{2a6d6} ext b 㐀 豈", "㎏ ㈱ ㍿ ℡ ™ ℃ Å", "Ω ohm vs Ω omega; K kelvin; µ micro vs μ mu", "a\u0300\u0316 a\u0316\u0300 reorder", "\u1100\u1161\u11a8 jamo", "ǅ ǆ ŉ ß ẞ ÿ Ÿ",
  "{\"id\":\"ke_0\",\"v\":0,\"ok\":true},{\"id\":\"ke_1\",\"v\":1.234,\"ok\":false}", "SGVsbG8gd29ybGQhIFRoaXMgaXMgYmFzZTY0Lg==", "9e3779b97f4a7c159e3779b97f4a7c15 deadbeef",
  "The quick brown fox jumps over the lazy dog. ".repeat(12), "Las páginas de alternativas convierten bien. ".repeat(12), "付费墙测试显示年度订阅的转化率更高".repeat(12)
];
