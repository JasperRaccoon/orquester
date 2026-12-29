import assert from "node:assert/strict";
import test from "node:test";

import { formatUsd } from "./format.ts";

test("a cost under a cent is not shown as nothing", () => {
  assert.equal(formatUsd(0.004), "<$0.01");
  assert.equal(formatUsd(0), "$0.00");
});
