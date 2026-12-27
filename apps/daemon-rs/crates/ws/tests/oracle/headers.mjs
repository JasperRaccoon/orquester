// The headers of a handshake as ws 8 reads and answers them: `node headers.mjs > ../golden/headers.json`, or
// `node headers.mjs <count> <seed>`.
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const lib = join(dirname(require.resolve("ws")), "lib");
const extension = require(join(lib, "extension.js"));
const subprotocol = require(join(lib, "subprotocol.js"));
const PerMessageDeflate = require(join(lib, "permessage-deflate.js"));

const [count = 400, seed = 1] = process.argv.slice(2).map(Number);
let s = seed;
const r = () => { s = (s + 0x6d2b79f5) >>> 0; let t = s; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32; };
const int = (n) => Math.floor(r() * n);
const pick = (...a) => a[int(a.length)];
const attempt = (f) => { try { return { ok: f() }; } catch (e) { return { error: `${e.name}: ${e.message}` }; } };

const PARAMS = ["server_no_context_takeover", "client_no_context_takeover", "server_max_window_bits", "client_max_window_bits"];
const bits = () => pick("8", "9", "10", "12", "15", "15", '"9"', "7", "16", "010", "0xa", "1e1", "9.0", "x");
const offer = () => {
  let t = "permessage-deflate";
  for (let n = int(4); n > 0; n--) { const p = r() < 0.04 ? "other" : pick(...PARAMS); t += pick("; ", ";") + p + (/bits/.test(p) ? (r() < (p[0] === "c" ? 0.5 : 0.95) ? `=${bits()}` : "") : r() < 0.04 ? "=1" : ""); }
  return t;
};
const noise = () => Array.from({ length: int(14) }, () => pick("a", "b", "a", "1", " ", "\t", ",", ";", "=", '"', "\\", "-", "(", "\u00e9")).join("");
const flag = () => pick(undefined, undefined, true, false);
const window = () => pick(undefined, undefined, undefined, false, 9, 12, 15);

const out = { extensions: [], protocols: [], accept: [] };
for (const t of ["", "a", "a,b", "a; b", 'a; b="c"', 'a; b="\\c"', 'a; b=""', "a;b=c, a;b;d=1;b=2", "a ", " a", "a b", "a;", "a,", "a;b c", 'a;b="c" ', 'a;b="c"d', "a;b=c d", "é", ...Array.from({ length: count }, noise)])
  out.extensions.push([t, attempt(() => Object.entries(extension.parse(t)).map(([k, v]) => [k, v.map((o) => Object.entries(o))]))]);
for (const t of ["", "a", "a,b", "a, b", "a,a", "a ", " a", "a b", ",a", "a,", "é,a", ...Array.from({ length: count }, noise)]) out.protocols.push([t, attempt(() => [...subprotocol.parse(t)])]);
for (let i = 0; i < count; i++) {
  const options = { serverNoContextTakeover: flag(), clientNoContextTakeover: flag(), serverMaxWindowBits: window(), clientMaxWindowBits: window() };
  const isServer = r() < 0.6;
  const header = Array.from({ length: isServer ? 1 + int(3) : 1 }, offer).join(", ");
  const made = attempt(() => {
    const e = new PerMessageDeflate({ ...options, isServer });
    const accepted = e.accept(extension.parse(header)["permessage-deflate"]);
    return extension.format({ "permessage-deflate": [accepted] });
  });
  out.accept.push([options, isServer, header, extension.format({ "permessage-deflate": new PerMessageDeflate({ ...options, isServer }).offer() }), made]);
}
const lines = (a) => `[\n${a.map((x) => JSON.stringify(x)).join(",\n")}\n]`;
process.stdout.write(`{${Object.entries(out).map(([k, v]) => `"${k}": ${lines(v)}`).join(",\n")}}\n`);
