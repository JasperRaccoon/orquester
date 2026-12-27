// The hand-written cases: sources that reach each branch of the lexer, parser and composer, and strings that need quoting.

export const DOCS = [
  "", " ", "\n", "\n\n", "# only a comment", "# a\n\n# b\n", "---", "---\n", "---\n---", "---\n---\n", "--- a", "--- |\n a\n", "--- # c\na\n", "...", "...\n", "a\n...\n", "a\n...\nb",
  "a\n---\nb\n", "---\na\n...\n---\nb\n...\n", "a\n... # end\n", "a\n... x\n", "\uFEFFa: 1", "\uFEFF---\na: 1", "a: 1\r\nb: 2\r\n", "a:\r\n  - 1\r\n  - |\r\n    x\r\n    y\r\n", "a: 1\rb: 2",
  // scalars
  "null", "~", "Null", "NULL", "nUll", "true", "True", "TRUE", "tRue", "yes", "Yes", "no", "on", "off", "y", "n", "0", "-0", "+0", "00", "007", "0o17", "0o8", "0x1F", "0xg", "0b101", "1_000", "-1_000.5", "+12", "1e3", "1E+3", "1.", ".5", "-.5",
  "1.5e-3", "1.50", "0.10", "12e03", ".inf", "-.inf", "+.Inf", ".INF", ".nan", ".NaN", ".NAN", "1:30", "1:30:45", "-1:30.5", "190:20:30", "9007199254740993", "123456789012345678901234567890", "1e400", "0x1FFFFFFFFFFFFFFF",
  "2024-01-01", "2024-1-1", "2024-01-01T10:20:30Z", "2024-01-01 10:20:30.123 +2", "2024-01-01t10:20:30.1234567-05:30", "2001-12-14 21:59:43.10 -5", "2024-13-45", "<<", "=", "- <<",
  // plain
  "a b  c", "a\nb\n\nc", "a\n b\n\n\n  c", "a #b", "a# b", "a:b", "a: b: c", "a :b", "a : b", ":a", ": a", "::", "-a", "- a", "-", "--", "?a", "? a", "?", "a?b", "a,b", "a]b", "[a", "a]", "a}", "{a", "@a", "`a", "%a", "%a: b", "a%b", "&", "& a", "*", "*a", "!", "! a", "|a", "|", ">", ">-", "a\tb", "a\t#c", "\ta", "a:\tb", "a: \tb",
  "a: b\n c", "a: b\nc", "a\nb: c", "a: b\n  c: d", "a: 'x' y", "a: \"x\" y", "a: |x\n b",
  // quoted
  "''", "\"\"", "'it''s'", "'a\n b\n\n c'", "\"a\\\n b\"", "\"a\n b\n\n c\"", "\"\\x41\\u0042\\U0001F600\"", "\"\\x4\"", "\"\\u12\"", "\"\\UFFFFFFFF\"", "\"\\q\"", "\"\\0\\a\\b\\e\\f\\n\\r\\t\\v\\N\\_\\L\\P\\ \\\"\\/\\\\\\\t\"", "\"unclosed", "'unclosed", "\"a\nb", "a: \"x\ny\"", "a: 'x\ny'", "\"a \\\n   \\ b\"", "\"tab\\\t\"",
  "\"a  \n  b\"", "\"a\t\n\tb\"", "'a' : b", "\"a\": b", "\"a\":b", "{\"a\":b}", "{\"a\":1,'b':2}", "[\"a\":b]", "\"\\ud83d\\ude00\"", "\"\\u263A\"", "\"---\n---\"", "\"a\n---\nb\"", "'a\n...\nb'",
  // block scalars
  "|\n a\n b\n", "|-\n a\n\n", "|+\n a\n\n", "|\n", "|+\n\n\n", "|2\n   a\n  b\n", "|2-\n   a\n", "|-2\n   a\n", "|0\n a", "|12\n a", "|x\n a", "| # c\n a\n", "|# c\n a\n", ">\n a\n b\n\n c\n  d\n e\n", ">-\n a\n\n\n b\n", ">+\n a\n b\n\n", ">\n\n\n a\n", ">2\n  a\n   b\n", "a: |\n  x\nb: >\n  y\n  z\n", "a: |\n x\n  y\n z\n",
  "a: |\nb: 1", "a: |\n\n  x\n   \n  y\n", "a: |\n    \n  x\n", "a: |\n  x\n y\n", "- |\n a\n- >\n b\n", "a: |1\n x\n", "a:\n  - |\n    x\n  - y", "|\na\n", "- |\na\n", "|\n\ta\n", "a: |\n\tx\n", "a: |+\n\n\n\nb: 1", ">\n a\n\tb\n c\n", "|\r\n a\r\n b\r\n", "a: |\n  x\n# c\n", "a: |\n  x\n  # not c\n",
  // block collections
  "a: 1\nb: 2", "a:\n  b:\n    c: 1\n", "a:\n- 1\n- 2\nb: 3", "a:\n  - 1\n  - 2", "- a\n- b", "- - a\n  - b\n- c", "- a: 1\n  b: 2\n- c: 3", "-\n  a\n-\n  - b", "- a\n b", "- a\n - b", " - a\n- b", "a:\n  b: 1\n c: 2", "a:\n  b: 1\n   c: 2", "  a: 1\nb: 2", "a: 1\n  b: 2",
  "? a\n: b", "? a\n? b\n", "? - a\n  - b\n: - c\n", "? |\n  block\n: x", "? a: 1\n  b: 2\n: c", "?\n: a", "? a\n:\n", "a:\n: b", ": a\n: b", "? []\n: x", "? {a: 1}\n: x", "[a, b]: c", "{a: 1}: c", "a: 1\na: 2", "a: 1\n'a': 2", "1: a\n\"1\": b", "null: a\n~: b", "? a\n: 1\n? a\n: 2",
  "a: - b", "a: -\n", "- a: - b", "a: b:", "a: ? b", "a\n: b", "a:\n\tb: 1", "a:\n\t- 1", "-\ta", "-\t- a", "- \ta: 1", "a: 1\n\tb: 2", "a:   \n  b", "a: # c\n  b", "key with spaces: v", "a b: c\nd e: f", "a: 1\n\n\nb: 2", "? a\n b\n: c",
  // flow
  "[]", "{}", "[ ]", "{ }", "[a, b]", "[a, b, ]", "[a,,b]", "[,]", "{,}", "[a b, c]", "[a: 1, b: 2]", "[? a : b]", "[?]", "{a}", "{a, b: c}", "{a: }", "{: a}", "{? a}", "{? a : b}", "{a:1}", "{a: 1, a: 2}", "{a: [1, {b: c}]}", "[[[]]]", "[a\n, b\n]", "[\na,\nb\n]", "a: [\n1,\n2\n]", "a: [\n  1,\n  2\n]", "a: {\n}\n", "a:\n  [\n  1\n  ]\n", "[a", "{a: 1", "[a}", "{a]", "[a] b", "{a: 1} b", "[a]]", "[a]: 1", "[a, # c\nb]", "[a # c\n]", "[# c\n]", "{ # c\n a: 1 }", "[a,#c\nb]", "[- a]", "[-]", "[a, - b]", "[\"a\", 'b', c]", "[a: b: c]", "{a: b: c}", "{a\nb: c}", "[a\nb: c]", "[ |\n x ]", "[&a b, *a]", "{*a : b}", "{x: &a b, y: *a}", "[!!str 1, !!int '2']", "[---]", "[\n---\n]", "[a:]", "[:a]", "[::]", "{a::b}", "{http://x.y/z: 1}", "[a, b]\n[c]", "{a: 1}\n{b: 2}", "[a]: [b]\n[c]: [d]", "{\"a\"}", "{\"a\", b}", "[ a:1 ]", "[a\t,\tb]", "a: [1,\n2]\nb: 3",
  // props
  "&a x", "&a", "&a\n", "!!str", "!!str 1", "!!int '1'", "!!int a", "!!float 1", "!!bool yes", "!!null ''", "!!map {a: 1}", "!!seq [1]", "!!map [1]", "!!seq {a: 1}", "!!map a", "!foo bar", "!foo [a]", "!foo {a: 1}", "!<tag:x,1> a", "!<x", "!<> a", "!e!x a", "%TAG !e! tag:e,1:\n---\n!e!x a", "%TAG ! tag:e,1:\n---\n!x a", "%TAG !! tag:e,1:\n---\n!!x a", "!!foo a", "!%41 a", "!x%zz a", "!x!y!z a", "! 1", "!!str &a 1", "&a !!str 1", "&a &b x", "!a !b x", "&a: b", "&a b: c", "&a *b", "!!str *a", "a: &x 1\nb: *x", "a: *x\nb: &x 1", "a: &x\n  b: 1\nc: *x\nd: *x", "a: &x [1, 2]\nb: *x", "- &x a\n- &x b\n- *x", "&x [*x]", "&x {a: *x}", "&x\na: 1", "&x a: 1\nb: 2", "a: &x\nb: *x", "a: !!str\nb: 1", "a: !!null\n", "- !!str\n- a", "&a\n- 1", "&a - 1", "!!set {a, b}", "!!set {a: 1}", "!!set\n? a\n? b\n", "!!omap [a: 1, b: 2]", "!!omap\n- a: 1\n- b: 2\n", "!!omap [a: 1, a: 2]", "!!omap [1]", "!!omap {a: 1}", "!!pairs [a: 1, a: 2]", "!!pairs [{a: 1, b: 2}]", "!!pairs [1]", "!!pairs a", "!!binary aGVsbG8=", "!!binary |\n aGVs\n bG8=\n", "!!binary [a]", "!!binary '!'", "!!timestamp 2024-01-01", "!!timestamp x", "!!merge a", "!!intx 1", "!up abc", "a: !up abc", "*x : 1", "a: &x 1\n*x : 2", "a: *x: 1", "&a.b-c x", "&a,b x", "[&a,b]", "&é x", "&a[ x", "*a b", "a: &x b\nc: *x d",
  // merge
  "a: &x {b: 1}\nc:\n  <<: *x\n  d: 2", "a: &x {b: 1}\nc:\n  <<: [*x, {e: 1}]\n  b: 2", "a: {<<: 1}", "a: {<<: [1]}", "<<: {a: 1}\n<<: {b: 2}", "<<: {a: 1}\na: 2", "a: 2\n<<: {a: 1}", "\"<<\": {a: 1}", "<<: *x", "<<: [*x]", "- &m {a: 1, <<: {b: 2}}\n- <<: *m",
  // comments
  "# before\na: 1 # one\n# mid\nb: 2\n# after\n", "# doc\n\n# a\na: 1\n", "a: 1\n\n# last\n", "a:\n  # in\n  b: 1\n  # tail\nc: 1\n", "a:\n  # in\n  - 1 # x\n  # y\n  - 2\n# z\n", "a: # on a\n  b: 1", "a: # on a\n  - 1", "- # c\n  a", "- # c\n  a: 1", "- a # c\n- b\n\n# d\n\n- e", "? a # k\n: b # v\n", "? # k\n  a\n: # v\n  b\n", "a: |  # hd\n  x\n", "a: 'x' # c\nb: \"y\" # d\n", "[a, # one\n b # two\n # three\n]", "{\n # x\n a: 1, # y\n # z\n b: 2\n}", "#a\n#b\n#c\n---\n#d\na\n#e\n...\n#f", "%YAML 1.2\n# c\n---\na", "a: 1 #not\nb: 1", "a:\n\n  # c\n\n  b: 1\n\n\n  c: 2\n", "&a # c\nb", "!t # c\nb", "&a # c\n- b", "a: &x # c\n  b: 1", "#\n#x\n# \n#  y\na", "- a\n#c\n", "- a\n  #c\n- b", "- a\n    #c\n- b", "a:\n#c\n  b", "a:\n#c\n- b", "a: b #c\n #d\nc: d", "a\n#c\nb",
  // directives
  "%YAML 1.2\n---\na: yes", "%YAML 1.1\n---\na: yes", "%YAML 1.3\n---\na", "%YAML 2.0\n---\na", "%YAML\n---\na", "%YAML 1.2 x\n---\na", "%YAML 1.2\na", "%FOO bar\n---\na", "%TAG !e!\n---\na", "%TAG\n---\na", "%TAG x y\n---\n!x a", "%YAML 1.1\n%YAML 1.2\n---\na: yes", "a\n%YAML 1.2\n---\nb", "a\n...\n%YAML 1.1\n---\nyes", "%YAML 1.1\n---\nyes\n---\nyes\n...\n---\nyes", "%TAG !e! tag:x:\n---\n!e!a 1\n---\n!e!a 2", "%YAML 1.2 # c\n---\na", "%",
  // indentation and structure errors
  "a: 1\n b: 2", "a:\n  - b\n c", "a:\n    b: 1\n  c: 2", "- a\n  b: 1", "a: b\n  - c", "a: 'b'\n  c", "a: [b\nc: d", "a: {b\nc: d", "a: \"b\nc: d", "key: [1, 2\nother: x", "x: }\n", "x: ]\n", "a:b\nc: d", "foo\nbar: baz\nqux", "- a\nb: c", "a: b\n- c", "a:\n- b\n-c\n", "?a: b", "'a'b: c", "[a]b: c", "a: >x\n b", "- - - a", "- - - a\n    - b\n  - c", "a: b # c: d", "name: [unclosed\n", "name: a\nname: b\n", "just a string\n", "a: @b", "a: `b", "- @", "a: %b", "a: b\n\u0000", "a: \u0007b", "\u0000", "a: b\u0085c", "a\u2028b: c\u2029d", "a: \u00a0b",
  // unicode and width
  "日本語: 値", "😀: 😀 # 😀", "é: è\nü: [ñ, ß]", `"${"é".repeat(90)}\n: x`, `${"x".repeat(1025)}: 1`, `${"x".repeat(1024)}: 1`, `"${"x".repeat(1100)}": 1`, `[${"x".repeat(1100)}: 1]`, `{${"x".repeat(1100)}: 1}`, `a: ${"word ".repeat(40)}`, `a: "${"word ".repeat(40)}"`, `a: '${"word ".repeat(40)}'`, `a: >\n  ${"word ".repeat(40)}\n`, `a:\n  b:\n    c: ${"word ".repeat(30)}x: y`, `${" ".repeat(70)}a: b: c`, `a: ${"x".repeat(90)} : b: c`,
  // what the daemon's tests parse
  "name: review\ndescription: \"Review: the current diff\"", "name: x\nallowed-tools: Read, Grep\nargument-hint: '[file]'", "name: a\ndescription: Use when: something", "model: *not-an-alias", "description: >\n  Folded\n  text\nmetadata:\n  version: 1.0\n", "id: ke_abc123def456\ntitle: \"A: b\"\ntags: [x, 'y z', \"q\"]\npostedAt: 2024-01-01T00:00:00.000Z\nurl: https://x.y/z?a=b#c\n"
];

export const STRINGS = [
  "", " ", "  ", "a", "a ", " a", "\ta", "a\t", "\t", "\n", "\n\n", "\n\n\n", "a\n", "a\n\n", "\na", "\n\na\n", "a\nb", "a\nb\n", "a\n\nb", "a\n b", " a\nb", "  a\n b\n", "a\n\n\n", "a\n \n", "a \nb", "a\n\tb", "\ta\nb", "a\r\nb", "a\rb", "\r", "a\n\r",
  "null", "~", "Null", "true", "True", "false", "yes", "no", "on", "Off", "y", "n", "N", "0", "-0", "007", "0o7", "0x1f", "0b1", "1_000", "1:30", "1:30:00", "1.5", "1e3", ".5", "1.", ".inf", "-.INF", ".nan", "+1", "2024-01-01", "2024-01-01T00:00:00Z", "<<", "=",
  "-", "- a", "-a", "--", "---", "--- a", "---a", "...", "... a", "?", "? a", "?a", ":", ": a", ":a", "a:", "a: b", "a:b", "a :b", "#", "# a", "#a", "a #b", "a#b", "a # b", ",", "a, b", "a,b", "[", "]", "[a]", "a[0]", "{", "}", "{a: b}", "a}", "&a", "*a", "!a", "!!str", "|", ">", "|-\n a", "%a", "@a", "`a`", "\"", "'", "\"a\"", "'a'", "it's", "say \"hi\"", "both ' and \"", "\\", "a\\b", "\\n", "C:\\x\\y", "a\\\nb",
  "\u0000", "\u0001\u001f", "\u0007\b\f\v\u001b", "\u007f", "\u0080\u009f", "\u0085", "\u00a0", "\u2028", "\u2029", "\ufeff", "a\ufeffb", "\ufffd", "\ufffe", "é", "日本語", "😀", "a😀b", "\u{1F468}\u200D\u{1F469}", "e\u0301", "\u200b",
  "x".repeat(79), "x".repeat(80), "x".repeat(81), "x".repeat(200), "word ".repeat(15), "word ".repeat(16).trim(), "word ".repeat(40).trim(), "word ".repeat(40), " " + "word ".repeat(40), "word  two   three    ".repeat(12), "é ".repeat(60), "日本 ".repeat(40), "😀 ".repeat(50),
  "a: ".repeat(40), "\"q\" ".repeat(30), "\\ ".repeat(50), "it's ".repeat(30), "x\ty ".repeat(30), "\t".repeat(100), " ".repeat(100), "\u0001 ".repeat(40),
  `line one\n${"word ".repeat(30)}\nline three`, `${"word ".repeat(30)}\n\n${"word ".repeat(30)}\n`, `a\n  ${"word ".repeat(30)}\nb\n`, `# heading\n\n- list\n- items\n\n\`\`\`sh\necho "hi" # c\n\`\`\`\n`, `${"word ".repeat(30)}\n`, ` lead ${"word ".repeat(30)}\nb`, `${"x".repeat(100)} ${"y".repeat(100)}`, `${"x".repeat(100)}\n${"y".repeat(100)}`,
  "Use when: the user asks", "Review: the current diff", "https://example.com/a?b=c#d", "user@example.com", "$HOME/x", "${{ inputs.a }}", "* bold *", "**bold**", "- item\n- item", "key: value\nother: value", "2024", "v1.2.3", "1.2.3", "#1", "a: |", "[x](y)", "<b>", "~/x", "~a", "100%", "%", "=1+1", "'''", "\"\"\"", "a\u2028b\nc", "__proto__", "constructor", "true\n", "null\n", "12\n", "...\n", "---\n", "a\n---\nb", "a\n...\nb", "\n---", "a\n#b", "a\n# b"
];

const PARSE_OPTIONS = [
  undefined, { prettyErrors: false }, { version: "1.1" }, { version: "1.1", customTags: "js-yaml" }, { strict: false }, { uniqueKeys: false }, { merge: true }, { schema: "json" }, { schema: "failsafe" }, { schema: "yaml-1.1" },
  { stringKeys: true }, { logLevel: "silent" }, { customTags: ["!up", "timestamp", "merge"] }, { customTags: ["binary", "set", "omap", "pairs", "floatTime", "intTime"] }, { resolveKnownTags: false }, { mapAsMap: true }, { maxAliasCount: 0 }, { version: "next" }, { compat: "yaml-1.1" }
];
const TEXT_OPTIONS = [
  undefined, { lineWidth: 0 }, { indent: 4 }, { indentSeq: false }, { collectionStyle: "flow" }, { collectionStyle: "block" }, { defaultStringType: "QUOTE_DOUBLE" }, { defaultStringType: "QUOTE_SINGLE" }, { defaultStringType: "BLOCK_LITERAL" }, { defaultStringType: "BLOCK_FOLDED" },
  { defaultStringType: "QUOTE_DOUBLE", defaultKeyType: "PLAIN", lineWidth: 0 }, { singleQuote: true }, { singleQuote: false }, { blockQuote: false }, { blockQuote: "folded" }, { blockQuote: "literal" }, { lineWidth: 20 }, { lineWidth: 30, minContentWidth: 0 }, { directives: true }, { directives: false },
  { doubleQuotedAsJSON: true, defaultStringType: "QUOTE_DOUBLE" }, { doubleQuotedMinMultiLineLength: 5, defaultStringType: "QUOTE_DOUBLE" }, { flowCollectionPadding: false, collectionStyle: "flow" }, { nullStr: "~", trueStr: "yes", falseStr: "no" }, { simpleKeys: true }, { trailingComma: true, collectionStyle: "flow", lineWidth: 20 }, { verifyAliasOrder: false }, { indent: 1 }, { indent: 0 }
];
const STRINGIFY_OPTIONS = [...TEXT_OPTIONS, { lineWidth: 0, version: "1.1" }, { version: "1.1" }, { schema: "json" }, { schema: "failsafe" }, { compat: "yaml-1.1" }, { flow: true }, { sortMapEntries: true }, { aliasDuplicateObjects: false }, { anchorPrefix: "id" }, { keepUndefined: true }, { customTags: ["timestamp", "binary", "set", "omap"] }];

function values() {
  const shared = { x: 1, y: [1, 2] };
  const arr = [1];
  const nested = { a: arr, b: [arr, { c: arr }] };
  let deep = 1;
  for (let i = 0; i < 12; i++) deep = i % 2 ? [deep] : { k: deep };
  return [
    undefined, null, true, false, 0, -0, 1, -1, 1.5, 1e21, 1e-7, 123456789012, 5e-324, 1.7976931348623157e308, NaN, Infinity, -Infinity, [], {}, [[]], [{}], { a: [] }, { a: {} }, [null], { a: null }, { a: undefined }, [undefined], { a: undefined, b: 1 }, [[1, 2], [3]], [[[1]]], [{ a: 1, b: 2 }, { c: 3 }], { a: { b: { c: 1 } } }, { a: [{ b: [1] }] },
    { 1: "a", 0: "b", z: 1 }, { "": 1 }, { "a b": 1, "a: b": 2, "- a": 3, "null": 4, "1": 5, "true": 6, "?": 7, "#": 8 }, { ["x".repeat(1100)]: 1 }, { ["word ".repeat(30)]: "word ".repeat(30) }, { "a\nb": 1 }, { "a\nb": { c: 1 } }, [{ "a\nb\n": [1] }], { __proto__x: 1, constructor: 2, toString: 3 }, { "<<": { a: 1 } }, { "<<": 1 },
    { a: shared, b: shared }, [shared, shared, shared.y], nested, deep, new Date(0), new Date("2024-02-30T10:20:30.120Z"), new Date("2024-01-01"), new Date(-62198755200000), new Date(NaN), { d: new Date(1e12) }, [new Date(0), "1970-01-01"], Buffer.from("hello"), Buffer.alloc(0), Buffer.alloc(120, 7), { b: Buffer.from([0, 255, 128]) }, new Map([["a", 1], [2, "b"], [null, 3]]), new Map([[{ a: 1 }, [1]], [[1, 2], { b: 1 }]]), new Map(), new Set(["a", 1, null]), new Set(), { m: new Map([["x", new Set([1])]]) },
    { name: "review", description: "Review: the current diff", tags: ["a", "b: c"], n: 1, ok: true }, { id: "ke_abc", title: "It's \"x\"", author: null, postedAt: "2024-01-01T00:00:00.000Z", summary: "line\nline two\n", tags: [] }, Array.from({ length: 30 }, (_, i) => i), Array.from({ length: 30 }, (_, i) => `item ${i}`), Object.fromEntries(Array.from({ length: 12 }, (_, i) => [`k${i}`, i]))
  ];
}

const EDIT_SOURCES = {
  config: "# top\nname: app # the name\nlist:\n  - one # 1\n  # before two\n  - two\nmap:\n  a: 1\n  'b': \"x\"\n  c: {d: 1, e: [1, 2]}\n\n# last\nend: |\n  text\n",
  seq: "- a\n- b: 1\n  c: 2\n- [x, y]\n",
  anchors: "base: &b {x: 1}\nuse: *b\ns: &t text\n",
  empty: "", scalar: "just text\n", nulls: "a:\nb: null\n", flow: "{a: 1, b: [1, 2], c: {d: x}}\n", set: "!!set {a, b}\n", omap: "!!omap [a: 1, b: 2]\n", complex: "? [k, 1]\n: v\n? {m: 1}\n: w\n1: one\ntrue: yes\n"
};
function edits(encode) {
  const obj = encode({ k: "v", l: [1, { m: null }] });
  const scripts = [
    [["set", "name", "new"], ["set", "added", 1], ["setIn", ["list", 0], "uno"], ["setIn", ["list", 5], "far"]],
    [["setIn", ["map", "a"], obj], ["setIn", ["map", "new", "deep", 2, "x"], true], ["setIn", ["map", "c", "d"], "flowed"], ["setIn", ["map", "c", "e", 1], obj]],
    [["set", "name", obj], ["setNode", ["n1"], obj], ["setNode", ["n2"], obj, { flow: true }], ["setIn", [], obj]],
    [["addIn", ["list"], "three"], ["addIn", ["list"], obj], ["addPair", ["map"], "z", obj], ["addPair", ["map"], "a", 1], ["addPair", [], "root", 1], ["addIn", [], "x"], ["addIn", [0], "x"], ["addIn", ["fresh", "way"], 1]],
    [["delete", "name"], ["delete", "nope"], ["deleteIn", ["list", 0]], ["deleteIn", ["map", "c", "d"]], ["deleteIn", ["map", "zz"]], ["deleteIn", ["name", "x"]], ["deleteIn", ["zz", "x", "y"]]],
    [["delete", 0], ["delete", "1"], ["set", 1, "x"], ["set", "0", "y"], ["set", "k", "z"], ["set", 4, null], ["hasIn", [4]], ["hasIn", [3]], ["hasIn", []]],
    [["deleteIn", []], ["setIn", ["a", 1, "b"], "x"], ["comment", ["a"], "comment", " tail"]],
    [["alias", ["map"], null, ["again"]], ["alias", ["list"], "lst", ["lagain"]], ["alias", ["base"], null, ["b2"]], ["alias", ["s"], "t", ["t2"]], ["alias", [0], "a", [3]], ["alias", ["nope"], null, ["x"]]],
    [["comment", ["name"], "comment", " changed"], ["comment", ["list"], "commentBefore", " list\n two lines"], ["comment", ["map", "a"], "commentBefore", " above a"], ["comment", ["list", 1], "spaceBefore", true], ["comment", [], "comment", " end of root"], ["docComment", "commentBefore", " doc before"], ["docComment", "comment", " doc after\n\n more"]],
    [["rename", "a", "A long name: with colon"], ["rename", 1, 2.5], ["rename", "x", null]],
    [["schema", "1.1"], ["set", "name", "yes"], ["set", "d", encode(new Date(0))], ["schema", "1.2", { schema: "json" }]],
    [["set", "u", encode(undefined)], ["set", "nan", encode(NaN)], ["set", "s", "multi\nline"], ["set", "e", ""], ["set", "map", "123"], ["set", "end", "short"], ["set", "end", "# c\nd\n"], ["set", 1, "uno"], ["set", true, "si"], ["hasIn", ["a"]], ["hasIn", ["map", "b"]], ["hasIn", ["nope", "b"]]]
  ];
  return Object.values(EDIT_SOURCES).flatMap((src) => scripts.map((ops) => ({ k: "edit", src, ops })));
}

export function cases(corpus, encode) {
  const mix = (i, list) => list[i % list.length];
  return {
    corpus: corpus.flatMap(({ src }, i) => [{ k: "doc", src }, { k: "doc", src, o: { version: "1.1", customTags: "js-yaml" }, so: mix(i, TEXT_OPTIONS) }].slice(0, src.length > 6000 ? 1 : 2)),
    documents: DOCS.flatMap((src, i) => [
      { k: "doc", src },
      ...PARSE_OPTIONS.slice(1).filter((_, j) => j < 3 || (i + j) % 4 === 0).map((o, j) => ({ k: "doc", src, o, so: mix(i + j, TEXT_OPTIONS) })),
      { k: "all", src }, { k: "parse", src }
    ]),
    strings: STRINGS.flatMap((s, i) => [
      ...STRINGIFY_OPTIONS.filter((_, j) => j < 2 || j === 10 || (i + j) % 5 === 0).map((o) => ({ k: "stringify", v: { $: "o", v: [["key", s], [s, [s]]] }, o })),
      { k: "stringify", v: s }, { k: "stringify", v: s, o: { version: "1.1", lineWidth: 0 } }
    ]),
    values: values().flatMap((v, i) => STRINGIFY_OPTIONS.filter((_, j) => j === 0 || (i + j) % 3 === 0).map((o) => ({ k: "stringify", v: encode(v), o }))),
    edits: edits(encode)
  };
}
export { PARSE_OPTIONS, TEXT_OPTIONS, STRINGIFY_OPTIONS };
