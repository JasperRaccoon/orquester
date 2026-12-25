import { write, rnd, int, pick, text, attempt, bits, randomDouble } from "./lib.mjs";
const docs = ['{"a":1,"b":[true,false,null],"c":{"d":"x\\u00e9\\n","e":-1.5e3}}', '[1,2,3]', '{"10":1,"2":2,"b":3,"1":4,"a":5,"01":6,"4294967295":7,"4294967294":8,"-1":9}', '"plain"', '"\\ud83d\\ude00 \\ud83d x \\ude00"', '{"a":1,"a":2,"b":3,"a":4}', '  {"k" : [ ] , "o" : { } }  ', '[0,-0,1.0,1e3,1E-7,1e21,123456789012345678901234567890,9007199254740993,18446744073709551615,-9223372036854775808,0.1,5e-324,1.7976931348623157e308]', '{"token":"sk-abc","long":"' + "y".repeat(40) + '"}', "null", "true", "\n{\r\n\"a\":\r1,\n\"b\":[\n1,\n2]\n}", '{"😀":"é😀","x":"漢字"}', '{"__proto__":1,"constructor":2}'];
const extra = ["", " ", "{", "}", "[", "]", "{\"a\"", "{\"a\":", "{\"a\":1", "{\"a\":1,", "{\"a\":1,}", "[1", "[1,", "[1,]", "tru", "trux", "nul", "NaN", "Infinity", "undefined", "[object Object]", "-", "-a", "01", "-01", "1.", "1.a", "1e", "1e+", "1ea", ".5", "+1", "'a'", "\"a", "\"a\\", "\"a\\x\"", "\"\\u12\"", "\"\\u12", "\"a\nb\"", "\"\t\"", "{a:1}", "{'a':1}", "{1:2}", "[1 2]", "{\"a\" 1}", "{\"a\":1 \"b\":2}", "1 2", "\"a\" \"b\"", "{}x", "[]]", "\ufeff{}", "\u00a01", "x".repeat(30), "[" + "1,".repeat(20) + "x]", "abcdefghij0123456789x", "abcdefghij0123456789", "\"" + "é".repeat(20) + "\"é", "<!DOCTYPE html><html>", "Not Found", "{\"a\":tru}", "{\"a\":\"b\" x", "[1,2", "\n\n  x", "\r\n\r\nx", "\r\rx\n", "😀", "[😀]", "[\"😀\",😀,1,2,3,4,5,6,7,8,9]", "\u0000", "1\u0000", "[1]\n\n  2", "{\"a\":1}\n{\"b\":2}\n"];
const bad = ["x", "\"", "\\", "{", "}", "[", "]", ",", ":", "1", "-", ".", "e", "\n", " ", "\u0001", "😀", "t", "n", "/"];
const cases = [...docs, ...extra];
for (let i = 0; i < 2500; i++) {
  let s = pick(docs);
  for (let k = 1 + int(2); k > 0; k--) {
    const at = int(s.length + 1);
    const mode = int(4);
    s = mode === 0 ? s.slice(0, at) : mode === 1 ? s.slice(0, at) + pick(bad) + s.slice(at) : mode === 2 ? s.slice(0, at) + s.slice(at + 1) : s.slice(0, at) + pick(bad) + s.slice(at + 1);
  }
  if (s.isWellFormed()) cases.push(s);
}
const value = (depth) => {
  switch (int(depth > 4 ? 4 : 7)) {
    case 0: return text(6);
    case 1: return randomDouble();
    case 2: return pick([true, false, null, 0, "", 1, -1, 1e21, 1e-7, 123456789]);
    case 3: return int(2 ** 31);
    case 4: return Array.from({ length: int(5) }, () => value(depth + 1));
    default: return Object.fromEntries(Array.from({ length: int(6) }, () => [rnd() < 0.3 ? String(int(30)) : text(3), value(depth + 1)]));
  }
};
for (let i = 0; i < 400; i++) { const s = JSON.stringify(value(0)); if (s.isWellFormed()) cases.push(s); }
write("json", {
  parse: cases.map((s) => { const r = attempt(() => JSON.parse(s)); return r.err ? [s, r.err] : [s, null, JSON.stringify(r.ok), JSON.stringify(r.ok, null, 2), JSON.stringify(r.ok, null, "\t"), String(Object.keys(r.ok ?? {}))]; }),
  numbers: Array.from({ length: 4000 }, randomDouble).map((n) => [bits(n), String(n), JSON.stringify(n)]),
});
