// What web-push answers without a network, with its random bytes, its keys and its clock fixed: `node details.mjs >
// ../golden/details.json`. A run of the package, never its source: it is MPL-2.0.
import { createRequire } from "node:module";
const require = createRequire(new URL("../../../../../daemon/package.json", import.meta.url));
const crypto = require("node:crypto");
const https = require("node:https");
const NOW = 1_800_000_000_789;
Date.now = () => NOW;
globalThis.Date = class extends Date { constructor(...a) { a.length ? super(...a) : super(NOW); } static now() { return NOW; } };
const SALT = Buffer.from(Array.from({ length: 16 }, (_, i) => (i * 37 + 200) & 255)), LOCAL = Buffer.from(Array.from({ length: 32 }, (_, i) => (i * 11 + 3) & 255));
const { randomBytes } = crypto;
crypto.randomBytes = (n, ...rest) => (n === 16 ? SALT : randomBytes(n, ...rest));
const createECDH = crypto.createECDH;
crypto.createECDH = (curve) => { const e = createECDH(curve); e.generateKeys = () => { e.setPrivateKey(LOCAL); return e.getPublicKey(); }; return e; };
const push = require("web-push");

const said = [];
for (const k of ["log", "warn", "error", "info"]) console[k] = (...a) => said.push([k, a.join(" ")]);
const receiver = createECDH("prime256v1"); receiver.setPrivateKey(Buffer.alloc(32, 9));
const app = createECDH("prime256v1"); app.setPrivateKey(Buffer.alloc(32, 7));
const keys = { p256dh: receiver.getPublicKey("base64url"), auth: "juarI8x__VnHvsOgfeAPHg" };
const vapid = { subject: "mailto:orquester@example.com", publicKey: app.getPublicKey("base64url"), privateKey: app.getPrivateKey("base64url") };
const FCM = "https://fcm.googleapis.com/fcm/send/x?y=1", GCM = "https://android.googleapis.com/gcm/send/x", MOZ = "https://updates.push.services.mozilla.com/wpush/v2/gAAAA";
const sub = { endpoint: MOZ, keys };

const unsigned = (v) => v.replace(/(eyJ[\w-]+\.[\w-]+)\.([\w-]+)/, (_, t, s) => `${t}.<${Buffer.from(s, "base64url").length}>`);
const headers = (h) => Object.entries(h).map(([k, v]) => [k, unsigned(String(v))]);
const bytes = (b) => (b === null ? null : b.length < 5000 ? b.toString("base64") : [b.length, crypto.createHash("sha256").update(b).digest("hex")]);
const attempt = (f) => {
  said.length = 0;
  let r;
  try { r = { ok: f() ?? null }; } catch (e) { r = { error: [e.name, e.message, e.code ?? null] }; }
  return said.length ? { ...r, said: [...said] } : r;
};
const payload = (p) => (p && typeof p === "object" ? Buffer.from(p.bytes) : p && p.startsWith("*") ? "x".repeat(Number(p.slice(1))) : p);
const details = (s, p, o) => { const d = push.generateRequestDetails(s, payload(p), o); return { method: d.method, headers: headers(d.headers), body: bytes(d.body), endpoint: d.endpoint, ...(d.proxy ? { proxy: d.proxy } : {}), ...(d.timeout !== undefined ? { timeout: d.timeout } : {}) }; };

const out = {};
// [subscription, payload, options, answer]. A payload "*n" is n characters.
out.details = [];
const D = (s, p, o) => out.details.push([s, p, o, attempt(() => details(s, p, o))]);
const V = { vapidDetails: vapid };
for (const p of [null, "", "a", "hello", "ñ漢🔑", { bytes: [] }, { bytes: [0, 255, 10] }]) for (const o of [{}, V, { ...V, contentEncoding: "aesgcm" }]) D(sub, p, o);
for (const n of [1, 3992, 3993, 3994, 4077, 4078, 4079, 4080, 4093, 4094, 4095, 4096, 4097, 8157, 8158, 8159, 8187, 8188, 8189, 12237, 20000]) for (const contentEncoding of ["aes128gcm", "aesgcm"]) D(sub, `*${n}`, { contentEncoding });
for (const s of [{ endpoint: "" }, { endpoint: MOZ }, { endpoint: MOZ, keys: { p256dh: "", auth: "" } }, { endpoint: MOZ, keys: { ...keys, auth: "" } }, { endpoint: MOZ, keys: { ...keys, p256dh: "" } }, { endpoint: MOZ, keys: { p256dh: "p", auth: "a" } }, { endpoint: MOZ, keys: { ...keys, auth: "b" } },
  { endpoint: MOZ, keys: { ...keys, auth: keys.auth + "AAAA" } }, { endpoint: MOZ, keys: { ...keys, auth: "juarI8x//VnHvsOgfeAPHg==" } }, { endpoint: MOZ, keys: { ...keys, p256dh: "A".repeat(87) } }, { endpoint: MOZ, keys: { ...keys, p256dh: keys.p256dh.replace(/.$/, "A") } }, { endpoint: MOZ, keys: { ...keys, p256dh: receiver.getPublicKey("base64") } }])
  for (const p of [null, "hi"]) D(s, p, {});
for (const o of [
  { TTL: 0 }, { TTL: 60 }, { TTL: 1.5 }, { TTL: -1 }, { timeout: 5000 }, { timeout: 0 }, { timeout: -5 }, { topic: "abc" }, { topic: "" }, { topic: "a".repeat(32) }, { topic: "a".repeat(33) }, { topic: "a b" }, { topic: "_-09AZ" }, { topic: "é" }, { topic: "a+" }, { topic: "é".repeat(40) },
  { urgency: "very-low" }, { urgency: "low" }, { urgency: "normal" }, { urgency: "high" },
  { headers: {} }, { headers: { "X-A": "1", TTL: "3" } }, { TTL: 1, headers: { TTL: "3" } }, { TTL: 1, headers: { ttl: "3" } }, { topic: "abc", headers: { Topic: "t", urgency: "low", Urgency: "x" } }, { TTL: 1, urgency: "low", headers: { urgency: "1", TTL: "3" } }, { TTL: -1, headers: { TTL: "1" } }, { headers: { headers: "1" } },
  { ...V, topic: "abc", urgency: "high", TTL: 1, headers: { "X-A": "1", "content-type": "z", Authorization: "q", "Content-Length": "5" } },
  { gcmAPIKey: "K" }, { gcmAPIKey: "" }, { proxy: "http://p:1" }, { proxy: "" }, { ...V, gcmAPIKey: "K" }, { ...V, gcmAPIKey: "K", contentEncoding: "aesgcm" }, { TTL: -1, urgency: "low", topic: "a b" }, { topic: "a b", vapidDetails: { ...vapid, subject: "" } },
  { ...V, headers: { "Crypto-Key": "mine" }, contentEncoding: "aesgcm" },
]) D(sub, "hello", o);
for (const endpoint of [FCM, GCM, "https://android.googleapis.com/gcm/sendx", "https://android.googleapis.com/gcm/sen", "http://android.googleapis.com/gcm/send", "https://fcm.googleapis.com/fcm/send", "https://fcm.googleapis.com/wp/x"])
  for (const o of [{}, V, { gcmAPIKey: "K" }, { ...V, gcmAPIKey: "K" }]) for (const p of [null, "x"]) D({ endpoint, keys }, p, o);

// Subjects and keys: what `setVapidDetails` and the option make of them.
out.vapid = [];
for (const v of [{}, { subject: "foo" }, { subject: "http://x" }, { subject: "https://x" }, { subject: "https:x" }, { subject: "mailto:" }, { subject: "HTTPS://x" }, { subject: "MAILTO:a" }, { subject: " mailto:a" }, { subject: "https://localhost" }, { subject: "https://localhost:3/a" }, { subject: "https://localhost.x" }, { subject: "https://127.0.0.1" }, { subject: "mailto:ñ@b" },
  { publicKey: "" }, { publicKey: "a" }, { privateKey: "" }, { privateKey: "a" }, { publicKey: vapid.publicKey + "=" }, { publicKey: "/" + vapid.publicKey.slice(1) }, { privateKey: vapid.privateKey + "=" }, { privateKey: "+" + vapid.privateKey.slice(1) }, { publicKey: vapid.publicKey + "AAAA" }, { privateKey: vapid.privateKey + "AAAA" }, { publicKey: "A".repeat(87) }, { privateKey: "_".repeat(42) + "8" }, { privateKey: " " + vapid.privateKey }]) {
  const all = { ...vapid, subject: "mailto:a@b.c", ...v };
  out.vapid.push([all, attempt(() => push.setVapidDetails(all.subject, all.publicKey, all.privateKey)), attempt(() => details(sub, null, { vapidDetails: all }))]);
}
push.setVapidDetails(null);

// [audience, subject, contentEncoding, expiration, answer].
out.jwt = [];
const day = Math.floor(NOW / 1000) + 86400;
for (const [aud, sub_, enc, exp] of [["", vapid.subject, "aes128gcm"], ["x", vapid.subject, "aes128gcm"], ["https://x", vapid.subject, "aes128gcm"], ["https://x/y?z", vapid.subject, "aesgcm"], ["https://x", "mailto:ñ\"\\\u2028@b", "aes128gcm"], ["https://x", "https://localhost", "aesgcm"], ["https://x", "x", "aes128gcm"],
  ...[0, -1, 1, day - 1, day, day + 1, day - 43200].map((e) => ["https://x", vapid.subject, "aes128gcm", e])])
  out.jwt.push([aud, sub_, enc, exp ?? null, attempt(() => headers(push.getVapidHeaders(aud, sub_, vapid.publicKey, vapid.privateKey, enc, exp)))]);
out.jwtKeys = vapid;

// [p256dh, auth, payload, contentEncoding, answer].
out.encrypt = [];
for (const [p, a, t, e] of [["", "", "", "aes128gcm"], ["a", "", "", "aes128gcm"], [keys.p256dh, "", "x", "aes128gcm"], [keys.p256dh, "b", "x", "aes128gcm"], [keys.p256dh, keys.auth, "", "aes128gcm"], [keys.p256dh, keys.auth, "", "aesgcm"], [keys.p256dh, keys.auth, "ñ", "aes128gcm"], [keys.p256dh, keys.auth, "ñ", "aesgcm"]])
  out.encrypt.push([p, a, t, e, attempt(() => { const r = push.encrypt(p, a, t, e); return { localPublicKey: r.localPublicKey.toString("base64"), salt: r.salt, cipherText: r.cipherText.toString("base64") }; })]);

// What is kept between calls: [[what, ...arguments, answer]].
out.global = [];
const G = (what, ...a) => out.global.push([what, ...a, attempt(() => (what === "details" ? details(...a) : what === "gcm" ? push.setGCMAPIKey(...a) : push.setVapidDetails(...a)))]);
const three = [vapid.subject, vapid.publicKey, vapid.privateKey];
G("vapid", ...three); G("details", sub, null, {}); G("vapid", "x", "y", "z"); G("details", sub, null, {}); G("gcm", "G"); G("details", sub, null, {}); G("details", { endpoint: GCM }, null, {}); G("details", { endpoint: FCM }, null, {}); G("details", { endpoint: GCM }, null, { gcmAPIKey: "own" }); G("details", { endpoint: GCM }, null, { gcmAPIKey: "" });
G("details", { endpoint: MOZ }, null, { vapidDetails: null }); G("details", { endpoint: GCM }, null, { gcmAPIKey: null }); G("vapid", null); G("details", sub, null, {}); G("details", { endpoint: FCM }, null, {}); G("gcm", ""); G("details", { endpoint: FCM }, null, {}); G("gcm", null); G("details", { endpoint: FCM }, null, {}); G("details", { endpoint: GCM }, null, {});

// Where a request goes: [endpoint, { hostname, port, path } or the error, the audience or the error].
out.urls = [];
const request = https.request;
let asked;
https.request = (o) => { asked = { hostname: o.hostname || null, port: o.port, path: o.path }; throw new Error("asked"); };
for (const endpoint of [FCM, GCM, MOZ, "nope", "https://", "https://X.com:0443/ä?q='a'\"<b>#f", "https://a.b?x", "https://a.b", "https://a.b/?", "https://a.b/?#", "https:/a/b", "https:a", "https:///a", "//h/p", "/p?q", "/p\\q?r", "https://h:99999/", "https://h:/x", "https://h:8a/x", "https://h\\x\\y?a\\b", "https://a_b.c/", "https://a b/c", " https://a/b ", "https://a/b\u00a0", "https://[::1]:3/x", "https://[::1]", "https://[::1", "https://[::G]/x", "https://a@b@c/x", "https://u%zz@c/x", "https://u:p@c/x@y", "https://a.b/%zz%20", "javascript:alert", "mailto:a@b", "wss://h", "foo://h", "foo:h/x", "https://h/a\nb\tc", "https://h/`{}|^", "https://xn--tda/", "https://\u00fc.com./\u00e9", "https://h#x?y", "https://h/a?b?c#d#e", "https://a%b/c", "https://a%20b/c", "https://a*b/c", "https://a,b/c", "https://.a./c", "https://-a-/c", "https://1.2.3/c", "https://0x7f.1/c", `https://${"a".repeat(260)}/x`, "https://\u3002/x", "https://ß.de/x", "https://A.B:443/x", "HTTPS://A/x", "http://a/x", "http:x", "https://a:80:90/x", "https://h/\u6f22", "h:80/x", "https://a/b c?d e"]) {
  let where;
  asked = null;
  const o = { vapidDetails: null };
  try { await push.sendNotification({ endpoint }, null, o); } catch (e) { where = asked ?? { error: [e.name, e.message, e.code ?? null] }; }
  const aud = attempt(() => JSON.parse(Buffer.from(push.generateRequestDetails({ endpoint }, null, V).headers.Authorization.split(".")[1], "base64url")).aud);
  out.urls.push([endpoint, where, aud]);
}
https.request = request;

const lines = (a) => (Array.isArray(a) ? `[\n${a.map((x) => JSON.stringify(x)).join(",\n")}\n]` : JSON.stringify(a));
process.stdout.write(`{${Object.entries(out).map(([k, v]) => `"${k}": ${lines(v)}`).join(",\n")}}\n`);
