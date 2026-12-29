import assert from "node:assert/strict";
import test from "node:test";

import { ApiError } from "../api-client.ts";
import { UnexpectedResponseError } from "../connection/failure.ts";
import { boxesErrorText } from "./errors.ts";

test("a failed boxes request names who answered, and with what", () => {
  const failed = (body?: unknown) => new ApiError(502, "DELETE", "/api/boxes/b1", undefined, body);
  assert.equal(boxesErrorText(failed({ code: "BOX_PROVIDER_ERROR", message: "Hetzner answered 500" })), "Hetzner answered 500");
  assert.equal(boxesErrorText(failed()), "Orquester answered 502.");
  // A captive portal's page is not an answer of Orquester's.
  assert.match(boxesErrorText(new UnexpectedResponseError(200, "text/html")), /answered 200 with "text\/html" instead of JSON/);
});
