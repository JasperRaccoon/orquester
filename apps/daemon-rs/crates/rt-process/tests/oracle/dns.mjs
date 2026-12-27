// A DNS server with canned answers, and what node:dns makes of them: node dns.mjs > ../golden/dns.json
// The replies are recorded, so that ../dns.rs can serve the very same ones.
import * as dgram from "node:dgram";
import * as dns from "node:dns";
import * as net from "node:net";
import { once } from "node:events";
import { domainToASCII } from "node:url";

const u16 = (n) => [n >> 8, n & 255];
const name = (s) => [...(s ? s.split(".").flatMap((l) => [Buffer.byteLength(l), ...Buffer.from(l)]) : []), 0];
const A = 1, NS = 2, CNAME = 5, PTR = 12, MX = 15, TXT = 16, AAAA = 28, SRV = 33;
const PTR_Q = [0xc0, 12]; // the question's name
const rr = (type, data, owner = PTR_Q) => [...owner, ...u16(type), 0, 1, 0, 0, 0, 60, ...u16(data.length), ...data];
const str = (s) => [Buffer.byteLength(s), ...Buffer.from(s)];
/** key `name/type` → { rcode, tc, answers, raw, silent } */
const zone = {
  "a.test/1": { answers: [rr(A, [1, 2, 3, 4]), rr(A, [5, 6, 7, 8])] },
  "alias.test/1": { answers: [rr(CNAME, name("a.test")), rr(A, [1, 2, 3, 4], name("a.test"))] },
  "alias.test/5": { answers: [rr(CNAME, name("a.test"))] },
  "a.test/28": { answers: [rr(AAAA, [0x20, 1, 0xd, 0xb8, ...Array(11).fill(0), 1]), rr(AAAA, [...Array(10).fill(0), 255, 255, 1, 2, 3, 4])] },
  "a.test/15": { answers: [rr(MX, [...u16(10), ...name("mx.a.test")]), rr(MX, [...u16(5), ...name("b.test")])] },
  "a.test/2": { answers: [rr(NS, [...name("ns1").slice(0, -1), 0xc0, 12])] },
  "a.test/16": { answers: [rr(TXT, [...str("one"), ...str("two ü")]), rr(TXT, str(""))] },
  "_x._tcp.a.test/33": { answers: [rr(SRV, [...u16(1), ...u16(2), ...u16(8080), ...name("host.a.test")])] },
  "4.3.2.1.in-addr.arpa/12": { answers: [rr(PTR, name("one.test")), rr(PTR, name("two.test"))] },
  [`1.${"0.".repeat(23)}8.b.d.0.1.0.0.2.ip6.arpa/12`]: { answers: [rr(PTR, name("six.test"))] },
  [`${domainToASCII("βόλος.test")}/1`]: { answers: [rr(A, [9, 9, 9, 9])] },
  "none.test/1": { rcode: 3 }, "empty.test/1": {}, "only-alias.test/1": { answers: [rr(CNAME, name("a.test"))] },
  "form.test/1": { rcode: 1 }, "fail.test/1": { rcode: 2 }, "notimp.test/1": { rcode: 4 }, "refused.test/1": { rcode: 5 }, "yx.test/1": { rcode: 6 },
  "short.test/1": { answers: [rr(A, [1, 2])] }, "cut.test/1": { count: 3, answers: [rr(A, [1, 2, 3, 4])] },
  "big.test/1": { tc: true, answers: [rr(A, [7, 7, 7, 7])] },
  "silent.test/1": { silent: true },
};
const replies = {};
function question(q) {
  const labels = [];
  let i = 12;
  while (q[i]) { labels.push(q.subarray(i + 1, i + 1 + q[i]).toString()); i += 1 + q[i]; }
  const type = q.readUInt16BE(i + 1);
  return { key: `${labels.join(".")}/${type}`, bytes: q.subarray(12, i + 5) };
}
function reply(q, tcp) {
  const { key, bytes } = question(q);
  const z = zone[key.toLowerCase()] ?? { rcode: 3 };
  if (z.silent) { replies[key.toLowerCase()] = null; return null; }
  const answers = z.tc && !tcp ? [] : (z.answers ?? []);
  const body = Buffer.from([0x81 | (z.tc && !tcp ? 2 : 0), 0x80 | (z.rcode ?? 0), 0, 1, ...u16(z.count ?? answers.length), 0, 0, 0, 0, ...bytes, ...answers.flat()]);
  (replies[key.toLowerCase()] ??= {})[tcp ? "tcp" : "udp"] = body.toString("hex");
  return Buffer.concat([q.subarray(0, 2), body]);
}
const udp = dgram.createSocket("udp4");
udp.on("message", (q, r) => { const a = reply(q, false); if (a) udp.send(a, r.port, r.address); });
udp.bind(0, "127.0.0.1");
await once(udp, "listening");
const port = udp.address().port;
const tcp = net.createServer((s) => s.on("data", (d) => { const a = reply(d.subarray(2), true); s.end(Buffer.concat([Buffer.from(u16(a.length)), a])); }));
await once(tcp.listen(port, "127.0.0.1"), "listening");

const shown = (e) => { const o = { name: e.name, message: e.message, code: e.code ?? null }; for (const k of ["syscall", "hostname"]) if (e[k] !== undefined) o[k] = e[k]; return o; };
const results = [];
const server = `127.0.0.1:${port}`;
const ask = async (fn, arg, options = { timeout: 200, tries: 1 }, servers = [server]) => {
  const r = new dns.promises.Resolver(options);
  r.setServers(servers);
  const got = await r[fn](arg).then((ok) => ({ ok }), (e) => ({ error: shown(e) }));
  results.push([fn, arg, got]);
};
for (const h of ["a.test", "A.Test", "a.test.", "alias.test", "none.test", "empty.test", "only-alias.test", "form.test", "fail.test", "notimp.test", "refused.test", "yx.test", "short.test", "cut.test", "big.test", "silent.test", "βόλος.test", "a..test", "x".repeat(64) + ".test", "1.2.3.4", "has space.test"]) await ask("resolve4", h);
await ask("resolve6", "a.test");
await ask("resolve6", "none.test");
await ask("resolveCname", "alias.test");
await ask("resolveCname", "a.test");
for (const f of ["resolveMx", "resolveNs", "resolveTxt"]) await ask(f, "a.test");
await ask("resolveSrv", "_x._tcp.a.test");
await ask("resolvePtr", "4.3.2.1.in-addr.arpa");
for (const ip of ["1.2.3.4", "2001:db8::1", "9.9.9.9", "nope"]) await ask("reverse", ip);

const setServers = [];
for (const list of [["1.1.1.1"], ["1.1.1.1:53", "8.8.8.8:5353"], ["::1"], ["[::1]"], ["[::1]:53"], ["[::1]:5353"], ["2001:DB8:0::1"], [], ["nope"], ["1.1.1.1:x"], ["[1.1.1.1]:53"], ["1.1.1.1:99999"], [""], ["localhost:53"]]) {
  const r = new dns.promises.Resolver();
  try { r.setServers(list); setServers.push([list, { ok: r.getServers() }]); } catch (e) { setServers.push([list, { error: shown(e) }]); }
}
const r = new dns.promises.Resolver();
r.setServers([server]);
const waiting = r.resolve4("silent.test").catch(shown);
setTimeout(() => r.cancel(), 30);
const cancelled = await waiting;
const lookups = {};
for (const h of ["127.0.0.1", "::1", "::ffff:1.2.3.4", ""]) lookups[h] = await dns.promises.lookup(h, { all: true }).catch(shown);
udp.close(); tcp.close();
process.stdout.write(`${JSON.stringify({ replies, results, setServers, cancelled, lookups }, null, 1)}\n`);
