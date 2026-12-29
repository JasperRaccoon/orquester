import assert from "node:assert/strict";
import { test } from "node:test";
import { installDom } from "../../../../testing/dom";
import { loadMathResolver } from "./mermaid-engine.ts";

test("leaves invalid math labels unresolved and refuses links in labels", async () => {
  installDom();
  const resolver = await loadMathResolver();
  assert.ok(resolver);
  const valid = resolver("x^2", 16);
  assert.ok(valid && "html" in valid && valid.html.includes("<msup>"));
  assert.doesNotMatch(valid.html, /annotation/);
  assert.equal(resolver("\\frac{1}{", 16), null);
  const link = resolver("\\href{https://evil.example/}{x}", 16);
  assert.ok(!(link && "html" in link && /href=/.test(link.html)), JSON.stringify(link));
});
