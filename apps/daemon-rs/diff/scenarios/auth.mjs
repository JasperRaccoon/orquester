import { createHmac } from "node:crypto";
import { PASSWORD, until } from "../lib/side.mjs";

const base32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
export function totp(secret, at = Date.now()) {
  let bits = "";
  for (const char of secret.replace(/=+$/, "")) bits += base32.indexOf(char).toString(2).padStart(5, "0");
  const key = Buffer.from(bits.match(/.{8}/g).map((byte) => parseInt(byte, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(at / 30_000)));
  const mac = createHmac("sha1", key).update(counter).digest();
  const offset = mac.at(-1) & 15;
  return String((mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, "0");
}
const from = (ip) => ({ headers: { "x-forwarded-for": ip } });
const login = (body, ip = "203.0.113.1") => [body, { auth: null, ...from(ip) }];

export default [
  {
    name: "auth",
    about: "login, bad credentials, bearer forms, sessions, API tokens, revocation closing streams",
    async run(d) {
      await d.start();
      await d.get("/api/auth/info", { auth: null });
      await d.get("/api/auth/info", { via: "unix" });
      await d.post("/api/auth/login", ...login({ username: "mapacho", password: "wrong-password" }));
      await d.post("/api/auth/login", ...login({ username: "someone", password: PASSWORD }));
      await d.post("/api/auth/login", ...login({ password: "" }));
      await d.post("/api/auth/login", ...login({ username: 7, password: PASSWORD }));
      const mine = (await d.post("/api/auth/login", { username: "  MAPACHO ", password: PASSWORD }, { auth: null, headers: { "user-agent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36" } })).json;
      const labelled = (await d.post("/api/auth/login", { username: "mapacho", password: PASSWORD, label: `  my\u0007 phone ${"x".repeat(200)}` }, { auth: null })).json;
      // The bearer in every spelling, and none.
      for (const authorization of [undefined, "Bearer nope", "bearer " + mine.token, "BEARER   " + mine.token, mine.token, "Basic abc"]) {
        await d.get("/api/info", { auth: null, headers: authorization ? { authorization } : {}, step: `GET /api/info with ${authorization?.replace(mine.token, "<mine>") ?? "no header"}` });
      }
      // The gate sees the decoded path and the route pattern.
      for (const path of ["/%61pi/info", "/api%2Finfo", "/api/%zz", "/api/nothing", "/events", "/mcp", "/nothing"]) await d.get(path, { auth: null });
      await d.get(`/api/fs/download?path=/&token=${mine.token}`, { auth: null, step: "download with ?token=" });
      await d.get(`/api/info?token=${mine.token}`, { auth: null, step: "info with ?token=" });
      await d.get("/api/auth/sessions", { auth: mine.token });
      await d.get("/api/auth/sessions", { via: "unix" });

      await d.post("/api/auth/verify-password", { password: PASSWORD });
      await d.post("/api/auth/verify-password", { password: "no" });
      await d.post("/api/auth/verify-password", { password: 1 });
      await d.post("/api/auth/verify-password", { password: PASSWORD }, { via: "unix" });

      await d.post("/api/auth/tokens", {});
      await d.post("/api/auth/tokens", { label: "ci" });
      await d.post("/api/auth/tokens", { label: "ci", password: "bad" });
      const api = (await d.post("/api/auth/tokens", { label: "ci", password: PASSWORD })).json;
      const local = (await d.post("/api/auth/tokens", { label: "local" }, { via: "unix" })).json;
      await d.get("/api/info", { auth: api.token, step: "info with an API token" });
      await d.get("/api/auth/sessions", { auth: api.token });

      // Revoking a session ends its open streams.
      const bus = await d.stream("/events", { headers: { authorization: `Bearer ${labelled.token}` } });
      const socket = await d.socket(`/ws?token=${labelled.token}`);
      const streams = await d.socket(`/ws-streams?token=${labelled.token}`);
      const sent = (frame) => streams.ws.send(JSON.stringify(frame));
      sent({ t: "open", id: "refused", path: "/api/info" });
      sent({ t: "open", id: "spaced", path: "/events?project=/a b" });
      sent({ t: "open", id: "bus", path: "/events?after=0&epoch=another" });
      const { text } = await streams.wait((item) => item.text.startsWith("bus\n"));
      sent({ t: "ping" });
      await streams.wait((item) => item.text === '{"t":"pong"}');
      const { payload } = JSON.parse(text.split("\n")[1]);
      d.record("event streams over one socket", { frames: streams.items.filter((item) => item.text.startsWith("{")), hello: { ...payload, seq: typeof payload.seq } });
      await d.delete(`/api/auth/sessions/${labelled.session.id}`);
      await bus.wait(() => false).catch((error) => d.record("the revoked session's event stream", /closed/.test(error.message)));
      await socket.wait(() => false).catch(() => d.record("the revoked session's socket", socket.closed));
      await d.get("/api/info", { auth: labelled.token, step: "info with a revoked token" });
      await streams.wait(() => false).catch(() => d.record("the revoked session's streams socket", streams.closed));
      await d.delete("/api/auth/sessions/not-a-session");
      const refused = await d.socket("/ws?token=wrong");
      await refused.wait(() => false).catch(() => d.record("a socket with a wrong token", refused.closed));

      await d.post("/api/auth/logout", undefined, { auth: mine.token });
      await d.get("/api/info", { auth: mine.token, step: "info after logout" });
      await d.post("/api/auth/sessions/revoke-others");
      await d.get("/api/info", { auth: local.token, step: "info with a revoked API token" });
      await d.get("/api/auth/sessions");

      await d.restart();
      await d.get("/api/auth/sessions", { step: "sessions after a restart" });
      await d.post("/api/auth/logout", undefined, { via: "unix" });
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "auth-lockout",
    about: "per-IP lockouts of passwords and tokens, trusted X-Forwarded-For, the owner staying in",
    async run(d) {
      await d.start();
      for (let i = 1; i <= 7; i++) await d.post("/api/auth/login", { username: "mapacho", password: `wrong-${i}` }, { auth: null, ...from("203.0.113.9"), step: `wrong password ${i}` });
      await d.post("/api/auth/login", { username: "mapacho", password: PASSWORD }, { auth: null, ...from("203.0.113.9"), step: "right password while locked" });
      await d.post("/api/auth/login", { username: "mapacho", password: PASSWORD }, { auth: null, ...from("203.0.113.10"), step: "right password from another address" });
      await d.post("/api/auth/login", { username: "mapacho", password: PASSWORD }, { auth: null, headers: { "x-forwarded-for": "203.0.113.9, 198.51.100.7" }, step: "a forged first hop" });
      for (let i = 1; i <= 12; i++) await d.get("/api/info", { auth: `bad-${i}`, ...from("203.0.113.20"), step: `wrong token ${i}` });
      await d.get("/api/info", { ...from("203.0.113.20"), step: "the owner's token from the locked address" });
      await d.get("/api/info", { auth: "bad-again", ...from("203.0.113.20"), step: "a wrong token after it" });
      for (let i = 1; i <= 6; i++) await d.post("/api/auth/tokens", { label: "x", password: `bad-${i}` }, { step: `wrong re-proof ${i}` });
      await d.post("/api/auth/tokens", { label: "x", password: PASSWORD }, { step: "right re-proof while the session is locked" });
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  },
  {
    name: "auth-second-factor",
    about: "TOTP enrolment, challenge login, wrong codes, recovery codes, disabling, an unreadable factor file",
    async run(d) {
      await d.start();
      await d.get("/api/auth/second-factor");
      await d.post("/api/auth/second-factor/enable", { code: "000000" });
      await d.post("/api/auth/second-factor/setup", {});
      await d.post("/api/auth/second-factor/setup", { password: "bad" });
      const setup = (await d.post("/api/auth/second-factor/setup", { password: PASSWORD }, { headers: { host: "orquester.example" } })).json;
      d.pairs.push([setup.secret, "<totp secret>"]);
      await d.post("/api/auth/second-factor/enable", { code: 5 });
      await d.post("/api/auth/second-factor/enable", { code: "00000x" });
      const codes = (await d.post("/api/auth/second-factor/enable", { code: totp(setup.secret) })).json.recoveryCodes;
      codes?.forEach((code, i) => d.pairs.push([code, `<recovery ${i}>`]));
      await d.post("/api/auth/second-factor/setup", { password: PASSWORD }, { step: "setup while on" });
      const challenge = async (step) => (await d.post("/api/auth/login", { username: "mapacho", password: PASSWORD }, { auth: null, ...from("203.0.113.30"), step })).json.challenge;
      let ticket = await challenge("password with the factor on");
      await d.post("/api/auth/login/second-factor", { challenge: ticket }, { auth: null, ...from("203.0.113.30") });
      await d.post("/api/auth/login/second-factor", { challenge: ticket, code: "abcdef" }, { auth: null, ...from("203.0.113.30"), step: "a wrong code" });
      // The alert is written behind the answer.
      await until("the wrong code is on record", async () => (await d.get("/api/auth/second-factor", { quiet: true })).json.lastFailedChallenge);
      await d.get("/api/auth/second-factor", { step: "status after a wrong code" });
      await d.post("/api/auth/login/second-factor", { challenge: ticket, code: codes[0] }, { auth: null, ...from("203.0.113.31"), step: "another address's challenge" });
      await d.post("/api/auth/login/second-factor", { challenge: ticket, code: ` ${codes[0].toUpperCase().replace("-", " ")} ` }, { auth: null, ...from("203.0.113.30"), step: "a recovery code" });
      await d.post("/api/auth/login/second-factor", { challenge: ticket, code: codes[1] }, { auth: null, ...from("203.0.113.30"), step: "a used challenge" });
      ticket = await challenge("the password again");
      await d.post("/api/auth/login/second-factor", { challenge: ticket, code: codes[0] }, { auth: null, ...from("203.0.113.30"), step: "a used recovery code" });
      await d.post("/api/auth/second-factor/dismiss-alert");
      await d.get("/api/auth/second-factor", { step: "status after the alert is dismissed" });
      await d.post("/api/auth/tokens", { label: "x", password: PASSWORD }, { step: "an API token without a code" });
      await d.post("/api/auth/second-factor/recovery-codes", { password: PASSWORD }, { step: "new recovery codes without a code" });
      const fresh = (await d.post("/api/auth/second-factor/recovery-codes", { password: PASSWORD, code: codes[2] })).json.recoveryCodes;
      fresh?.forEach((code, i) => d.pairs.push([code, `<fresh ${i}>`]));
      await d.post("/api/auth/second-factor/disable", { password: PASSWORD, code: codes[3] }, { step: "disable with a retired code" });
      await d.stop();
      d.recordAppdir("appdir with the factor on");
      await d.start();
      await d.get("/api/auth/second-factor", { step: "status after a restart" });
      await d.post("/api/auth/second-factor/disable", { password: PASSWORD, code: fresh?.[0] });
      await d.post("/api/auth/second-factor/disable", { password: PASSWORD, code: fresh?.[1] }, { step: "disable while off" });
      await d.post("/api/auth/second-factor/recovery-codes", {}, { via: "unix" });
      await d.stop();
      d.seed("auth-second-factor.json", "{ not json", 0o600);
      await d.start();
      await d.get("/api/auth/second-factor", { step: "status with an unreadable file" });
      await d.post("/api/auth/login", { username: "mapacho", password: PASSWORD }, { auth: null, step: "login with an unreadable file" });
      await d.stop();
      d.recordAppdir();
      d.recordLogs();
    }
  }
];
