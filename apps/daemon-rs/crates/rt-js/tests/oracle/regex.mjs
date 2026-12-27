// Every regular expression literal in the daemon and its packages, run over a corpus of the kinds of text it reads.
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { write, text, piece } from "./lib.mjs";
const root = fileURLToPath(new URL("../../../../../../", import.meta.url));
const ts = createRequire(`${root}apps/daemon/package.json`)("typescript");
const literals = new Map();
(function walk(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) { if (e.name !== "node_modules") walk(p); continue; }
    if (!/\.(m?ts|mjs)$/.test(e.name) || /\.d\.m?ts$/.test(e.name)) continue;
    const visit = (n) => { if (n.kind === ts.SyntaxKind.RegularExpressionLiteral) literals.set(n.text, true); ts.forEachChild(n, visit); };
    visit(ts.createSourceFile(p, fs.readFileSync(p, "utf8"), 99, true));
  }
}).call(null, `${root}apps/daemon/src`);
for (const p of ["api", "config", "registry"]) for (const f of fs.readdirSync(`${root}packages/${p}/src`, { recursive: true }).sort()) if (/\.ts$/.test(f)) {
  const visit = (n) => { if (n.kind === ts.SyntaxKind.RegularExpressionLiteral) literals.set(n.text, true); ts.forEachChild(n, visit); };
  visit(ts.createSourceFile(f, fs.readFileSync(`${root}packages/${p}/src/${f}`, "utf8"), 99, true));
}
const corpus = [
  "", "a", "\n", "😀", "a😀b", "x\n\ny\r\nz", "https://github.com/acme/Repo-Name.git?x=1#frag", "git@github.com:acme/repo.git", "ssh://git@host.example:2222/~u/r.git",
  "2026-10-03T04:05:06.789Z", "Error: ENOENT: no such file or directory, open '/home/u/x.txt'", "  leading and trailing  ", "\tindent\n\t\tmore\n", "```ts\nconst a = `b${c}`;\n```\n",
  "| a | b |\n|---|:-:|\n| 1 | 2 |", "# Title\n\n- [ ] todo\n- [x] done\n1. one\n", "<div class=\"a b\" id='c'>text &amp; more</div><br/>", "<task id=\"t1\" state=\"done\">\n<task_result>\nhello\n</task_result>",
  "KEY=value\nexport TOKEN='sk-abcdef0123456789'\n# comment\nPASSWORD=\"p w\"", "{\"a\":1,\"b\":\"c\\\"d\",\"token\":\"xyz\"}", "claude-opus-4-1-20250805[1m]", "gpt-5.1-codex-max high", "1,234,567.89 $5.00 12% 3.5k 42ms 1h30m",
  "\u001b[31mred\u001b[0m \u001b]0;title\u0007 \u001b[2K\r50%", "C:\\Users\\me\\file.txt", "/var/lib/orquester/workspaces/acme/app/src/index.ts:12:34", "../../etc/passwd", "file name (1).png", "@user mentioned #123 and !45",
  "550e8400-e29b-41d4-a716-446655440000", "192.168.1.10:8080 [::1]:443 fe80::1%eth0", "main\nfeature/x-1\n* (HEAD detached at abc1234)", "diff --git a/x b/y\nindex 1234567..89abcde 100644\n--- a/x\n+++ b/y\n@@ -1,3 +1,4 @@ fn\n-old\n+new\n",
  "The café’s naïve façade — “quoted” … Ünïcödé ĳ ſ K İ", "漢字かなカナ 한국어 Ελληνικά עברית العربية हिन्दी", "👩‍👩‍👧 family 🇪🇸 flag 👍🏽", "data:image/png;base64,iVBORw0KGgo=", "name: test\ndescription: >\n  folded\n---\nbody", "rate limit reached: try again in 5 minutes (429)",
  "Authentication failed for 'https://x:tok@github.com/a/b'", "npm ERR! code E404", "user@example.com, Foo Bar <foo.bar+baz@ex-ample.co.uk>", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "\"quoted\" 'single' `tick`", "a,b;c|d&e=f?g", "\u0000\u0001\u007f\u0085\u2028\u2029\ufeff", "Mon Tue 10:30 PM Jan 5, 2026", "$1 $& ${x} {{ nodes.Fetch.output }}",
  ...Array.from({ length: 25 }, () => text(14)),
];
const rows = [...literals.keys()].map((literal) => {
  const cut = literal.lastIndexOf("/");
  const source = literal.slice(1, cut), flags = literal.slice(cut + 1);
  const re = new RegExp(source, flags), all = new RegExp(source, flags.replace("g", "") + "g");
  const hash = createHash("sha1");
  for (const s of corpus) {
    const matches = [...s.matchAll(all)].map((m) => [m.index, ...m.map((g) => g ?? null)]);
    hash.update(JSON.stringify([matches, s.replace(re, "<$&|$1|$2>"), s.split(new RegExp(source, flags)).map(piece), s.search(re)]).replace(/\\ud[89a-f][0-9a-f]{2}/g, "\ufffd") + "\n");
  }
  return [source, flags, hash.digest("hex")];
});
write("regex", { corpus, rows });
