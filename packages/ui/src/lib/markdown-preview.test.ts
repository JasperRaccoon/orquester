import assert from "node:assert/strict";
import { it } from "node:test";

import { renderMarkdownDocument } from "./markdown-preview.ts";

it("heading ids match GitHub's for headings with quotes, ampersands and code", () => {
  const html = renderMarkdownDocument("## What's new\n\n## Q & A\n\n## The `<T>` type\n\n## Q & A\n\n## & more\n", "t", "dark");
  assert.deepEqual(
    [...html.matchAll(/<h2 id="([^"]*)"/g)].map((match) => match[1]),
    ["whats-new", "q--a", "the-t-type", "q--a-1", "-more"]
  );
});
