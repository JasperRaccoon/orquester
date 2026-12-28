import assert from "node:assert/strict";
import { killErrorCode } from "./system-format";

// Refusal codes are read off the ApiError body, duck-typed.
assert.equal(killErrorCode({ body: { code: "PROCESS_PROTECTED" } }), "PROCESS_PROTECTED");
assert.equal(killErrorCode({ body: { code: "SOMETHING_ELSE" } }), null);
assert.equal(killErrorCode(new Error("network down")), null);

console.log("system-format.check.ts OK");
