import * as c from "node:crypto";
import { attempt } from "./lib.mjs";
// Printed for `golden.rs`, which runs this itself: fresh keys each time, and no private key in the repository.
const data = Buffer.from("the signed text é");
const pairs = { rsa: c.generateKeyPairSync("rsa", { modulusLength: 2048 }), ed25519: c.generateKeyPairSync("ed25519"), p256: c.generateKeyPairSync("ec", { namedCurve: "P-256" }), p384: c.generateKeyPairSync("ec", { namedCurve: "P-384" }), p521: c.generateKeyPairSync("ec", { namedCurve: "P-521" }) };
const keys = Object.entries(pairs).map(([name, { publicKey, privateKey }]) => ({
  name, publicJwk: publicKey.export({ format: "jwk" }), privateJwk: privateKey.export({ format: "jwk" }),
  spki: publicKey.export({ type: "spki", format: "pem" }), pkcs8: privateKey.export({ type: "pkcs8", format: "pem" }), der: publicKey.export({ type: "spki", format: "der" }).toString("hex"),
  pkcs1: name === "rsa" ? [publicKey.export({ type: "pkcs1", format: "pem" }), privateKey.export({ type: "pkcs1", format: "pem" })] : null,
  sec1: name[0] === "p" ? privateKey.export({ type: "sec1", format: "pem" }) : null,
  signatures: (name === "ed25519" ? [null] : name === "rsa" ? ["sha1", "sha256", "sha384", "sha512", "md5", "RSA-SHA256", null] : ["sha256", "sha384", "sha512"]).map((a) => [a, c.sign(a, data, privateKey).toString("base64"), c.sign(a, data, { key: privateKey, dsaEncoding: "ieee-p1363" }).toString("base64")]),
}));
const jwks = [{}, { kty: "RSA" }, { kty: "RSA", n: "!!", e: "AQAB" }, { kty: "RSA", n: "", e: "" }, { kty: "RSA", n: 5, e: "AQAB" }, { kty: "EC", crv: "P-256" }, { kty: "EC", crv: "P-256", x: "AA", y: "AA" }, { kty: "EC", crv: "zz", x: "AA", y: "AA" }, { kty: "OKP", crv: "Ed25519" }, { kty: "OKP", crv: "Ed25519", x: "AA" }, { kty: "oct", k: "AA" }];
const encrypted = pairs.rsa.privateKey.export({ type: "pkcs8", format: "pem", cipher: "aes-256-cbc", passphrase: "x" });
const messages = ["", "abc", "é😀", "x".repeat(1000)];
const key16 = Buffer.alloc(16, 7), key32 = Buffer.alloc(32, 9), iv = Buffer.alloc(12, 3);
const gcm = [key16, key32].map((key) => { const e = c.createCipheriv(`aes-${key.length * 8}-gcm`, key, iv); e.setAAD(Buffer.from("aad")); return [key.toString("hex"), Buffer.concat([e.update(data), e.final()]).toString("hex"), e.getAuthTag().toString("hex")]; });
const a = c.createECDH("prime256v1"), b = c.createECDH("prime256v1"); a.generateKeys(); b.generateKeys();
console.log(JSON.stringify({
  data: data.toString("hex"), keys, encrypted,
  jwks: jwks.map((j) => [j, attempt(() => c.createPublicKey({ key: j, format: "jwk" }).type), attempt(() => c.createPrivateKey({ key: j, format: "jwk" }).type)]),
  pems: ["zzz", encrypted, pairs.rsa.publicKey.export({ type: "spki", format: "pem" }), "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----"].map((p) => [p, attempt(() => c.createPrivateKey(p).type)]),
  hashes: messages.flatMap((m) => ["md5", "sha1", "sha224", "sha256", "sha384", "sha512"].map((h) => [h, m, c.createHash(h).update(m).digest("hex"), c.createHash(h).update(m).digest("base64"), c.createHash(h).update(m).digest("base64url")])),
  hmacs: messages.map((m) => [m, ...["sha1", "sha256"].map((h) => c.createHmac(h, "kéy").update(m).digest("hex"))]),
  gcm, hkdf: Buffer.from(c.hkdfSync("sha256", "ikm", "salt", "info", 42)).toString("hex"),
  ecdh: [a.getPrivateKey("hex"), a.getPublicKey("hex"), b.getPublicKey("hex"), a.computeSecret(b.getPublicKey()).toString("hex")],
  errors: [attempt(() => c.createHash("zz")), attempt(() => c.timingSafeEqual(Buffer.alloc(1), Buffer.alloc(2))), attempt(() => c.sign("sha256", data, pairs.ed25519.privateKey)), attempt(() => c.sign("sha256", data, pairs.rsa.publicKey)), attempt(() => c.sign("zz", data, pairs.rsa.privateKey))],
}));
