import assert from "node:assert/strict";

import { WorkflowError } from "../errors.ts";

/** The `WorkflowError` a promise must reject with. */
export async function rejects(promise: Promise<unknown>, status: number, code: string): Promise<WorkflowError> {
  try {
    await promise;
  } catch (error) {
    assert.ok(error instanceof WorkflowError, `expected a WorkflowError, got ${String(error)}`);
    assert.equal(error.status, status, error.message);
    assert.equal(error.code, code, error.message);
    return error;
  }
  assert.fail(`expected ${code}`);
}
