import { test } from "node:test";
import assert from "node:assert/strict";
import { clampBrowserPickPayload } from "./browser-pick.ts";

function snippet(textSnippet: string): string | undefined {
  return clampBrowserPickPayload({ page: {}, target: { selector: "p", tagName: "P", textSnippet } })?.target.textSnippet;
}

test("a secret after a space, an auth scheme or a quote is redacted, and markup after a label is kept", () => {
  assert.equal(snippet("Authorization: Bearer eyJabc next"), "Authorization=<redacted> next");
  assert.equal(snippet("password: hunter2 next"), "password=<redacted> next");
  assert.equal(snippet("password: \"hunter2\" next"), "password=<redacted>\" next");
  assert.equal(snippet("?api_key=abc&page=2"), "?api_key=<redacted>&page=2");
  assert.equal(snippet("Password: <input name=\"p\">"), "Password=<redacted> <input name=\"p\">");
});

test("every pair of a Cookie header, any auth scheme's value and a quoted key's value are redacted", () => {
  assert.equal(snippet("Cookie: a=1; sid=SECRET; theme=\"x y\"; b=SECRET next"), "Cookie=<redacted> next");
  assert.equal(snippet("Authorization: Digest abc next"), "Authorization=<redacted> next");
  assert.equal(snippet("Authorization: Digest username=\"u\", response=\"SECRET\" next"), "Authorization=<redacted> next");
  assert.equal(snippet("Authorization: opaque\nHost: example.com"), "Authorization=<redacted>\nHost: example.com");
  assert.equal(snippet("{\"password\": \"correct \\\"horse\\\" & more\", \"user\": \"ann\"}"), "{\"password=<redacted>\", \"user\": \"ann\"}");
  assert.equal(snippet("{'Cookie': 'a=1; sid=SECRET', 'x': 1}"), "{'Cookie=<redacted>', 'x': 1}");
  assert.equal(snippet("<input placeholder=\"Password:\"><p>Cookie: a=1; b=2</p>"), "<input placeholder=\"Password=<redacted>\"><p>Cookie=<redacted></p>");
});
