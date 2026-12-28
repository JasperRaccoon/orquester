import { test } from "node:test";
import assert from "node:assert/strict";
import { clampBrowserPickPayload } from "./browser-pick.ts";

test("a secret after a space, an auth scheme or a quote is redacted, and markup after a label is kept", () => {
  const snippet = (textSnippet: string): string | undefined =>
    clampBrowserPickPayload({ page: {}, target: { selector: "p", tagName: "P", textSnippet } })?.target.textSnippet;
  assert.equal(snippet("Authorization: Bearer eyJabc next"), "Authorization=<redacted> next");
  assert.equal(snippet("password: hunter2 next"), "password=<redacted> next");
  assert.equal(snippet("password: \"hunter2\" next"), "password=<redacted>\" next");
  assert.equal(snippet("?api_key=abc&page=2"), "?api_key=<redacted>&page=2");
  assert.equal(snippet("Password: <input name=\"p\">"), "Password=<redacted> <input name=\"p\">");
});
