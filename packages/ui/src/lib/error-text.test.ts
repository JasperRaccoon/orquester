import assert from "node:assert/strict";
import test from "node:test";

import { ApiError } from "./api-client.ts";
import { UnexpectedResponseError } from "./connection/failure.ts";
import { errorText } from "./error-text.ts";

test("a failed request names who answered, and with what", () => {
  const failed = (body?: unknown) => new ApiError(502, "DELETE", "/api/boxes/b1", undefined, body);
  assert.equal(errorText(failed({ code: "BOX_PROVIDER_ERROR", message: "Hetzner answered 500" })), "Hetzner answered 500");
  assert.equal(errorText(failed()), "Orquester answered 502.");
  // A captive portal's page is not an answer of Orquester's.
  assert.match(errorText(new UnexpectedResponseError(200, "text/html")), /answered 200 with "text\/html" instead of JSON/);
});
