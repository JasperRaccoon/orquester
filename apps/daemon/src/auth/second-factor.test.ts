/**
 * The second-factor store (`auth/second-factor.ts`): enabling, codes used up exactly once (also
 * when checked concurrently and across a restart), recovery-code input forms, the tolerant file,
 * and failing closed on a file it cannot use.
 */

import assert from "node:assert/strict";
import { readFile, rm, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import { tempDir } from "../fs-testing.ts";
import { SecondFactorStore, SecondFactorUnavailableError } from "./second-factor.ts";
import { authenticatorCode } from "./testing.ts";
import { generateTotpSecret } from "./totp.ts";

const quiet = { warn: () => undefined, error: () => undefined };

const tempFile = async (t: TestContext): Promise<string> => join(await tempDir(t), "auth-second-factor.json");

function clock(start = Date.parse("2026-11-22T10:00:00.000Z")): { now: () => number; advance: (ms: number) => void } {
  let t = start;
  return { now: () => t, advance: (ms) => (t += ms) };
}

async function enabled(t: TestContext) {
  const file = await tempFile(t);
  const time = clock();
  const store = new SecondFactorStore({ file, now: time.now, logger: quiet });
  await store.load();
  const secret = generateTotpSecret();
  const codes = await store.enable(secret, authenticatorCode(secret, time.now()));
  assert.ok(Array.isArray(codes));
  return { file, time, store, secret, codes };
}

test("no file is off; enabling persists the secret and only digests of the recovery codes, at 0600", async (t) => {
  const { file, time, store, secret, codes } = await enabled(t);
  assert.equal(codes.length, 10);
  for (const code of codes) assert.match(code, /^[0-9a-hjkmnp-tv-z]{5}-[0-9a-hjkmnp-tv-z]{5}$/);
  assert.equal(new Set(codes).size, 10);
  assert.deepEqual(store.status(), { enabled: true, enabledAt: new Date(time.now()).toISOString(), recoveryCodesRemaining: 10, unavailable: false, lastFailedChallenge: null });
  assert.equal(await store.enable(secret, authenticatorCode(secret, time.now())), "enabled");

  const text = await readFile(file, "utf8");
  for (const code of codes) assert.ok(!text.includes(code) && !text.includes(code.replace("-", "")), "no recovery code on disk");
  assert.equal((await stat(file)).mode & 0o777, 0o600);

  const reloaded = new SecondFactorStore({ file, now: time.now, logger: quiet });
  await reloaded.load();
  assert.equal(reloaded.status().recoveryCodesRemaining, 10);
  const off = new SecondFactorStore({ file: join(file, "..", "missing.json"), logger: quiet });
  await off.load();
  assert.equal(off.isEnabled(), false);
});

test("an unreadable file is logged without quoting it", async (t) => {
  const file = await tempFile(t);
  await writeFile(file, '{"version":1,"totp":{"secret":JBSWY3DPEHPK3PXP}}');
  const lines: string[] = [];
  const store = new SecondFactorStore({ file, logger: { warn: () => undefined, error: (line: string) => void lines.push(line) } });
  await store.load();
  assert.equal(store.status().unavailable, true);
  assert.match(lines.join("\n"), /^auth-second-factor\.json does not parse \(not JSON\); /);
});

test("enabling needs a current code for the pending secret", async (t) => {
  const time = clock();
  const store = new SecondFactorStore({ file: await tempFile(t), now: time.now, logger: quiet });
  await store.load();
  const secret = generateTotpSecret();
  assert.equal(await store.enable(secret, authenticatorCode(secret, time.now() - 120_000)), "invalid-code");
  assert.equal(await store.enable(secret, "not a code"), "invalid-code");
  assert.equal(store.isEnabled(), false);
});

test("an authenticator code works once, its step stays used across a restart, and the enrolling code is used", async (t) => {
  const { file, time, store, secret } = await enabled(t);
  assert.equal(await store.verify(authenticatorCode(secret, time.now())), false, "the code that enabled it");
  time.advance(30_000);
  const code = authenticatorCode(secret, time.now());
  assert.equal(await store.verify(` ${code.slice(0, 3)} ${code.slice(3)} `), true, "spaces are ignored");
  assert.equal(await store.verify(code), false, "replayed");

  const reloaded = new SecondFactorStore({ file, now: time.now, logger: quiet });
  await reloaded.load();
  assert.equal(await reloaded.verify(code), false, "replayed after a restart");
  time.advance(30_000);
  assert.equal(await reloaded.verify(authenticatorCode(secret, time.now())), true);
});

test("a recovery code works once in any typed form; regenerating replaces all of them", async (t) => {
  const { file, store, codes } = await enabled(t);
  const [first, second] = codes;
  const typed = first!.toUpperCase().replace("-", " ").replace(/0/g, "O").replace(/1/g, "l");
  assert.equal(await store.verify(typed), true);
  assert.equal(await store.verify(first!), false, "used up");
  assert.equal(store.status().recoveryCodesRemaining, 9);

  const fresh = await store.regenerateRecoveryCodes();
  assert.equal(fresh?.length, 10);
  assert.equal(await store.verify(second!), false, "the old codes stop working");
  assert.equal(await store.verify(fresh![0]!), true);
  const reloaded = new SecondFactorStore({ file, logger: quiet });
  await reloaded.load();
  assert.equal(reloaded.status().recoveryCodesRemaining, 9);
  assert.equal(await reloaded.verify(fresh![0]!), false, "used up across a restart");
});

test("the same code checked concurrently succeeds exactly once", async (t) => {
  const { time, store, secret, codes } = await enabled(t);
  time.advance(30_000);
  const code = authenticatorCode(secret, time.now());
  const totp = await Promise.all(Array.from({ length: 5 }, () => store.verify(code)));
  assert.equal(totp.filter(Boolean).length, 1);
  const recovery = await Promise.all(Array.from({ length: 5 }, () => store.verify(codes[3]!)));
  assert.equal(recovery.filter(Boolean).length, 1);
});

test("a change whose write fails does not take effect: enabling stays off until a write succeeds", async (t) => {
  const dir = join(await tempFile(t), "..");
  const parent = join(dir, "daemon");
  const file = join(parent, "auth-second-factor.json");
  const time = clock();
  const store = new SecondFactorStore({ file, now: time.now, logger: quiet });
  await store.load();
  // A regular file where the file's directory should be: every write fails until it goes.
  const block = () => writeFile(parent, "");
  const unblock = () => rm(parent, { recursive: true, force: true });
  await block();
  const secret = generateTotpSecret();
  const code = authenticatorCode(secret, time.now());
  await assert.rejects(store.enable(secret, code));
  assert.equal(store.isEnabled(), false, "not on with recovery codes nobody saw, nor off on disk only");

  await unblock();
  const codes = await store.enable(secret, code);
  assert.ok(Array.isArray(codes));
  const reloaded = new SecondFactorStore({ file, logger: quiet });
  await reloaded.load();
  assert.equal(reloaded.isEnabled(), true);

  await unblock();
  await block();
  await assert.rejects(store.disable());
  assert.equal(store.isEnabled(), true);
  await assert.rejects(store.verify(codes[0]!));
  assert.equal(await store.verify(codes[0]!), false, "a code whose use could not be written stays refused");
});

test("unknown fields survive changes; disabling drops the secret and codes", async (t) => {
  const { file, store } = await enabled(t);
  const onDisk = JSON.parse(await readFile(file, "utf8"));
  await writeFile(file, JSON.stringify({ ...onDisk, futureKey: [1], totp: { ...onDisk.totp, futureField: "kept" } }));
  const reloaded = new SecondFactorStore({ file, logger: quiet });
  await reloaded.load();
  await reloaded.recordFailedChallenge("203.0.113.9");
  assert.equal(reloaded.status().lastFailedChallenge?.ip, "203.0.113.9");
  let written = JSON.parse(await readFile(file, "utf8"));
  assert.deepEqual(written.futureKey, [1]);
  assert.equal(written.totp.futureField, "kept");

  await reloaded.dismissAlert();
  assert.equal(reloaded.status().lastFailedChallenge, null);
  assert.equal(await reloaded.disable(), true);
  assert.equal(await reloaded.disable(), false);
  written = JSON.parse(await readFile(file, "utf8"));
  assert.equal(written.totp, undefined);
  assert.deepEqual(written.recoveryCodes, []);
  assert.deepEqual(written.futureKey, [1]);
  assert.equal(reloaded.isEnabled(), false);
});

test("a file it cannot parse counts as on, refuses every check and change, and is never rewritten", async (t) => {
  const file = await tempFile(t);
  const garbage = '{"version":1,"totp":{"secret":"truncated';
  await writeFile(file, garbage);
  const store = new SecondFactorStore({ file, logger: quiet });
  await store.load();
  assert.equal(store.isEnabled(), true);
  assert.equal(store.status().unavailable, true);
  const secret = generateTotpSecret();
  for (const attempt of [
    () => store.verify("123456"),
    () => store.enable(secret, authenticatorCode(secret, Date.now())),
    () => store.regenerateRecoveryCodes(),
    () => store.disable(),
    () => store.recordFailedChallenge("203.0.113.1"),
    () => store.dismissAlert()
  ]) {
    await assert.rejects(attempt(), SecondFactorUnavailableError);
  }
  assert.equal(await readFile(file, "utf8"), garbage);
});
