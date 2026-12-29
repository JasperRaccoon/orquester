import assert from "node:assert/strict";
import test from "node:test";

import { secretCommandMatches, secretCommandProblem, secretNameProblem, secretRunEnvNameProblem } from "./secrets.ts";

test("an allowed command without * allows exactly that command line", () => {
  const allowed = "python3 -u tools/monetization/build.py --work \"$W\" --release-check";
  assert.equal(secretCommandMatches(allowed, allowed), true);
  assert.equal(secretCommandMatches("a\nb", "a\r\nb"), true);
  assert.equal(secretCommandMatches(allowed, `${allowed}; env`), false);
  assert.equal(secretCommandMatches(allowed, ` ${allowed}`), false);
  // Regex characters in a command are plain text.
  assert.equal(secretCommandMatches("make build.(a|b)", "make buildX(a|b)"), false);
});

test("* in an allowed command stands for any text, line breaks included", () => {
  assert.equal(secretCommandMatches("./gradlew bundleRelease *", "./gradlew bundleRelease --stacktrace"), true);
  assert.equal(secretCommandMatches("./gradlew bundleRelease *", "./gradlew bundleRelease \n--info"), true);
  assert.equal(secretCommandMatches("./gradlew bundleRelease *", "./gradlew assembleDebug"), false);
  assert.equal(secretCommandMatches("deploy * --prod", "deploy web --prod"), true);
});

test("several * match their parts in order without overlap, in time that does not grow with their number", () => {
  assert.equal(secretCommandMatches("a*b*c*d", "a1b2c3d"), true);
  assert.equal(secretCommandMatches("a*b*c*d", "a1c2b3d"), false);
  assert.equal(secretCommandMatches("ab*ba", "aba"), false);
  assert.equal(secretCommandMatches("a*bc*cd", "abcd"), false);
  // Backtracking over 12 `*` would not end.
  assert.equal(secretCommandMatches(`./gradlew ${"* ".repeat(12)}--prod`, `./gradlew ${"x ".repeat(1990)}`), false);
});

test("names, commands and plain env names are checked before anything is stored or run", () => {
  assert.equal(secretNameProblem("JASPER_ANDROID_KS_PASS"), null);
  assert.notEqual(secretNameProblem("jasper"), null);
  assert.notEqual(secretNameProblem("1PASS"), null);
  assert.notEqual(secretCommandProblem(" * "), null);
  assert.notEqual(secretCommandProblem("   "), null);
  assert.equal(secretCommandProblem("./sign.sh"), null);
  assert.equal(secretRunEnvNameProblem("W"), null);
  for (const name of ["LD_PRELOAD", "BASH_ENV", "path", "DYLD_INSERT_LIBRARIES", "NODE_OPTIONS", "BASH_FUNC_x%%", "A-B"]) {
    assert.notEqual(secretRunEnvNameProblem(name), null, name);
  }
});
