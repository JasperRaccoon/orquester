import assert from "node:assert/strict";
import { test } from "node:test";

import { excerpt } from "./error-text.ts";

test("excerpt keeps a text at the limit, cuts a longer one and never halves a character", () => {
  assert.equal(excerpt("abcd", 4), "abcd");
  assert.equal(excerpt("abcde", 4), "abcd…");
  assert.equal(excerpt("abc😀d", 4), "abc…");
});
