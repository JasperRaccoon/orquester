// node tests/oracle/ip.mjs > tests/golden/ip.json
import net from "node:net";
let seed = 7;
const rnd = (n) => (seed = (seed * 1103515245 + 12345) % 2147483648) % n;
const hex = () => rnd(65536).toString(16);
const v4 = () => [rnd(256), rnd(256), rnd(256), rnd(256)].join(".");
const fixed = ["", " ", "1.2.3.4", "01.2.3.4", "1.2.3", "1.2.3.4.5", "256.1.1.1", "1.2.3.4 ", "0.0.0.0", "::", "::1", ":::", "1::", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7::", "::2:3:4:5:6:7:8",
  "1:2:3:4:5:6:7::8", "1::2::3", "::ffff:1.2.3.4", "::1.2.3.4", "1:2:3:4:5:6:1.2.3.4", "1:2:3:4:5:1.2.3.4", "1:2:3:4:5:6:7:1.2.3.4", "::ffff:01.2.3.4", "fe80::1%eth0", "fe80::1%", "fe80::1%a b", "fe80::1%a%b",
  "[::1]", "12345::", "g::", "::1%lo-0.x:1", "::1/64", "1.2.3.4%eth0", "ＡＢ::1", "é", "FE80::ABCD", "1:2:3:4:5:6:7", "1:2:3:4:5:6:7:", ":1:2:3:4:5:6:7", "::ffff:1.2.3", "::ffff:1.2.3.256", "::ffff:102:304"];
const words = [...fixed];
for (let i = 0; i < 400; i++) {
  const n = 1 + rnd(9), at = rnd(3) ? rnd(n + 1) : -1;
  let g = Array.from({ length: n }, hex);
  if (rnd(4) === 0) g[n - 1] = v4();
  let s = at < 0 ? g.join(":") : `${g.slice(0, at).join(":")}::${g.slice(at).join(":")}`;
  words.push(s);
}
const isIP = words.map((s) => [s, net.isIP(s)]);
const lists = [];
for (let i = 0; i < 60; i++) {
  const list = new net.BlockList(), rules = [];
  for (let k = 0; k < 1 + rnd(4); k++) {
    const six = rnd(2) === 1;
    const near = () => (six ? ["::", `::ffff:${v4()}`, `${hex()}::${hex()}`, "2001::", `fe80::${hex()}`][rnd(5)] : ["10.0.0.0", v4(), "127.0.0.1", "0.0.0.0"][rnd(4)]);
    const fam = six ? "ipv6" : "ipv4";
    const kind = rnd(3);
    if (kind === 0) { const a = near(); list.addAddress(a, fam); rules.push(["address", a, fam]); }
    else if (kind === 1) { const a = near(), p = rnd(six ? 129 : 33); list.addSubnet(a, p, fam); rules.push(["subnet", a, p, fam]); }
    else { const a = near(), b = near(); let ok = true; try { list.addRange(a, b, fam); } catch { ok = false; } rules.push(["range", a, b, fam, ok]); }
  }
  const checks = [];
  for (const a of ["10.0.0.0", "10.1.2.3", "127.0.0.1", "0.0.0.0", "255.255.255.255", v4(), v4(), v4(), "nope", "::1"]) checks.push([a, "ipv4", list.check(a, "ipv4")]);
  for (const a of ["::", "::1", "::ffff:10.1.2.3", "::ffff:127.0.0.1", `::ffff:${v4()}`, "::a00:1", "2001::1", "fe80::1", `${hex()}::${hex()}`, "nope", "1.2.3.4", "fe80::1%eth0"]) checks.push([a, "ipv6", list.check(a, "ipv6")]);
  for (const r of rules) if (typeof r[1] === "string") checks.push([r[1], r[1].includes(":") ? "ipv6" : "ipv4", list.check(r[1], r[1].includes(":") ? "ipv6" : "ipv4")]);
  lists.push({ rules, checks });
}
console.log(JSON.stringify({ isIP, lists }));
