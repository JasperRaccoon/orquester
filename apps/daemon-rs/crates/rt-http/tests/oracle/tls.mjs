// What Node says of each certificate: [chain, key, ca, servername, result]. tls_test.rs asks the port the same.
import tls from "node:tls";
import https from "node:https";
import net from "node:net";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";

const dir = mkdtempSync(`${tmpdir()}/rt-tls-`);
execFileSync("bash", [fileURLToPath(new URL("certs.sh", import.meta.url)), dir]);
const read = (f) => readFileSync(`${dir}/${f}`);
const cases = [["good", "good", null], ["good", "good", "root"], ["good", "good", "root", "127.0.0.1"], ["good", "good", "root", "a.wild.test"], ["good", "good", "root", "A.Wild.Test"],
  ["good", "good", "root", "a.b.wild.test"], ["good", "good", "root", "wild.test"], ["good", "good", "other"], ["goodfull", "good", "other"], ["sub", "sub", "root"], ["subfull", "sub", "root"],
  ["subfull", "sub", "other"], ["suball", "sub", "other"], ["subfull", "sub", "inter"], ["sub", "sub", "inter"], ["old", "old", "root"], ["old", "old", "other"], ["future", "future", "root"],
  ["cnonly", "cnonly", "root", "cnonly.test"], ["cnonly", "cnonly", "root"], ["selfs", "selfs", null], ["selfs", "selfs", "selfs"], ["wrong", "wrong", "wrong"],
  ["wrong", "wrong", "wrong", "127.0.0.1"], ["wrong", "wrong", null],
  ["good", "good", "forged"], ["cnonly", "cnonly", "forged", "cnonly.test"]];
const out = [];
const listen = (s) => new Promise((r) => s.listen(0, "127.0.0.1", () => r(s.address().port)));
for (const [cert, key, ca, name = "localhost"] of cases) {
  const s = tls.createServer({ cert: read(`${cert}.pem`), key: read(`${key}.key`) }, (c) => { c.on("error", () => {}); c.once("data", () => c.end(`HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nsni=${c.servername}`)); });
  s.on("tlsClientError", () => {});
  const port = await listen(s);
  const result = await new Promise((done) => {
    const at = { host: "127.0.0.1", port, agent: false, ...(ca && { ca: read(`${ca}.pem`) }), ...(name !== "127.0.0.1" && { servername: name }) };
    https.get(at, (res) => { let t = ""; res.on("data", (c) => (t += c)); res.on("end", () => done(t)); }).on("error", (e) => done([e.name, e.code, e.message, e.reason ?? null, e.host ?? null]));
  });
  out.push([cert, key, ca, name, result]);
  s.close();
}
writeFileSync(new URL("../golden/tls.json", import.meta.url), out.map((x, i) => (i ? "," : "[") + JSON.stringify(x)).join("\n") + "]\n");
rmSync(dir, { recursive: true, force: true });
process.exit();
