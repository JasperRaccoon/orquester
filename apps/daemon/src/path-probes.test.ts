import assert from "node:assert/strict";
import { test } from "node:test";

import { isInside } from "./path-probes.ts";

test("isInside holds the root and what is below it, and nothing beside or above it", () => {
  for (const path of ["/w/app", "/w/app/", "/w/app/src/a.ts", "/w/app/..foo", "/w/app/a/../b"]) assert.equal(isInside("/w/app", path), true, path);
  for (const path of ["/w/app-2", "/w", "/", "/w/app/../other"]) assert.equal(isInside("/w/app", path), false, path);
  assert.equal(isInside("/", "/etc"), true);
});
