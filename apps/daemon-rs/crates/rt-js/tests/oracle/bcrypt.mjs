// bcryptjs 3 itself: `node bcrypt.mjs > ../golden/bcrypt.json`.
import { createRequire } from "node:module";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const bcrypt = require("bcryptjs").default ?? require("bcryptjs");

const attempt = (f) => { try { const v = f(); return { ok: Number.isNaN(v) ? null : v }; } catch (e) { return { error: e.message }; } };
const SALT = "abcdefghijklmnopqrstuu", OTHER = "./ABCDEFGHIJKLMNOPQRST";
const passwords = ["", "a", "correct horse battery staple", "contraseña", "密码🔑", "\0", "a\0b", "x".repeat(71), "x".repeat(72), "x".repeat(73), `${"x".repeat(72)}different`, "é".repeat(35), "é".repeat(36), "é".repeat(37), "🔑".repeat(18), "🔑".repeat(19), "p".repeat(5000), "\u00ff\u00a3"];
const salts = [`$2b$04$${SALT}`, `$2a$05$${OTHER}`, `$2y$04$${SALT}`, `$2$04$${SALT}`];
const odd = [
  "", "$", "$2", "$2b", "$2b$", "$2b$04", "$2b$04$", "$1b$04$" + SALT, "2b$04$" + SALT, "$3$04$" + SALT, "$2x$04$" + SALT, "$2B$04$" + SALT, "$2b04$" + SALT, "$2é$04$" + SALT, "$2",
  "$2b$4$" + SALT, "$2b$004$" + SALT, "$2b$00$" + SALT, "$2b$03$" + SALT, "$2b$32$" + SALT, "$2b$99$" + SALT, "$2b$ab$" + SALT, "$2b$ 4$" + SALT, "$2b$0x$" + SALT, "$2b$4 $" + SALT, "$2b$04#" + SALT, "$2b$04%" + SALT, "$2b$04-" + SALT,
  "$2b$04$" + SALT.slice(1), "$2b$04$" + SALT.slice(0, 21), "$2b$04$" + SALT + "ignored$$$", "$2b$04$" + "a".repeat(21) + "*", "$2b$04$abc*" + SALT.slice(4), "$2b$04$ab*d" + SALT.slice(4), "$2b$04$a*cd" + SALT.slice(4), "$2b$04$*bcd" + SALT.slice(4), "$2b$04$abcé" + SALT.slice(4), "$2b$04$🔑cd" + SALT.slice(4),
  "$2b$04$" + SALT.slice(0, 21) + "z", "$2a$ab$", "$2$xx$" + SALT, "$2$04", "$2$$$$",
];
const out = { hash: [], compare: [], rounds: [], salt: [], truncates: [], encode: [], decode: [] };
for (const p of passwords) for (const s of salts) out.hash.push([p, s, attempt(() => bcrypt.hashSync(p, s))]);
for (const s of odd) out.hash.push(["pw", s, attempt(() => bcrypt.hashSync("pw", s))]);
const good = bcrypt.hashSync("pw", salts[0]);
const hashes = [good, bcrypt.hashSync("pw", salts[1]), bcrypt.hashSync("pw", salts[2]), bcrypt.hashSync("pw", salts[3]), good.replace("$2b", "$2a"), good.slice(1), good + "a", good.slice(0, 59) + "a", good.slice(0, 59) + "é", "", "x".repeat(60), "é".repeat(60), "$2x" + good.slice(3), "$2b$03" + good.slice(6), "$2b$ab" + good.slice(6), "$2b$04$" + "*".repeat(53), good.replace("$04$", "$04a"), "$2b$04$" + "🔑".repeat(26) + "a"];
for (const h of hashes) {
  for (const p of ["pw", "pW", ""]) out.compare.push([p, h, attempt(() => bcrypt.compareSync(p, h))]);
  out.rounds.push([h, attempt(() => bcrypt.getRounds(h))]);
  out.salt.push([h, attempt(() => bcrypt.getSalt(h))]);
}
for (const h of ["$2b$12$", "$$ 7x", "$$-3", "$$", "$"]) out.rounds.push([h, attempt(() => bcrypt.getRounds(h))]);
for (const [p, h] of [["x".repeat(80), bcrypt.hashSync("x".repeat(72), 4)], ["x".repeat(71), bcrypt.hashSync("x".repeat(72), 4)]]) out.compare.push([p, h, attempt(() => bcrypt.compareSync(p, h))]);
for (const p of passwords) out.truncates.push([p, bcrypt.truncates(p)]);
const bytes = Array.from({ length: 24 }, (_, i) => (i * 89 + 7) & 255);
for (const n of [0, 1, 2, 3, 4, 5, 15, 16, 23, 24, 25]) out.encode.push([bytes, n, attempt(() => bcrypt.encodeBase64(bytes, n))]);
for (const t of ["", "a", "ab", "abc", "abcd", "abcde", SALT, "ab*d", "abc*ef", "*", "a*", "abcd efg", "ab\u00e9", "\u{1f511}ab"]) for (const n of [0, 1, 2, 3, 4, 16, 100]) out.decode.push([t, n, attempt(() => bcrypt.decodeBase64(t, n).map((b) => b & 255))]);
const lines = (a) => `[\n${a.map((x) => JSON.stringify(x)).join(",\n")}\n]`;
process.stdout.write(`{${Object.entries(out).map(([k, v]) => `"${k}": ${lines(v)}`).join(",\n")}}\n`);
