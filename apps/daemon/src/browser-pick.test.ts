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

test("a secret in JSON escaped as an attribute or as a string is redacted, also one cut off by the end", () => {
  assert.equal(snippet("<p data-p=\"{&quot;password&quot;:&quot;SEC RET&quot;,&quot;user&quot;:&quot;ann&quot;}\">"), "<p data-p=\"{&quot;password=<redacted>&quot;,&quot;user&quot;:&quot;ann&quot;}\">");
  assert.equal(snippet("{&#34;password&#34;:&#34;SEC\\&#34;RET&#34;}"), "{&#34;password=<redacted>&#34;}");
  assert.equal(snippet("{\\\"password\\\":\\\"SEC \\\\\\\"RET\\\",\\\"user\\\":\\\"ann\\\"}"), "{\\\"password=<redacted>\\\",\\\"user\\\":\\\"ann\\\"}");
  assert.equal(snippet("Authorization: Digest username=\\\"u\\\", response=\\\"SECRET\\\" next"), "Authorization=<redacted> next");
  assert.equal(snippet("{\"password\":\"SEC RET"), "{\"password=<redacted>");
  assert.equal(snippet("title=\"Authorization: Digest realm=&quot;a b&quot;, response=&quot;SECRET&quot;\">next"), "title=\"Authorization=<redacted>\">next");
  assert.equal(snippet("Authorization: Digest realm=\"a b\", response=\"SEC RET"), "Authorization=<redacted>");
});

test("a cookie's pairs after a value with quotes, spaces or JSON are redacted, up to the enclosing quote, tag or line end", () => {
  assert.equal(snippet("Cookie: a=x y; sid=SECRET next"), "Cookie=<redacted> next");
  assert.equal(snippet("Cookie: p={\"a\":1}; sid=SECRET next"), "Cookie=<redacted> next");
  assert.equal(snippet("Cookie: a=1; p={\"k\": \"SEC RET\", \"l\":[\"x\"]} next"), "Cookie=<redacted> next");
  assert.equal(snippet("Cookie: a=it's; sid=SECRET\nHost: x; y=1"), "Cookie=<redacted>\nHost: x; y=1");
  assert.equal(snippet("\"Cookie: p={\\\"a\\\":\\\"b\\\"}; sid=SECRET\", \"x; y=1\""), "\"Cookie=<redacted>\", \"x; y=1\"");
  assert.equal(snippet("<a title=\"Cookie: a=1; sid=SECRET\" rel=\"x; y=1\">text; z=1</a>"), "<a title=\"Cookie=<redacted>\" rel=\"x; y=1\">text; z=1</a>");
});
