import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { InlineDiff } from "./InlineDiff";

test("a deleted file with -- and ++ lines keeps its name and counts every one of them", () => {
  const diff = [
    "diff --git a/db/schema.sql b/db/schema.sql",
    "deleted file mode 100644",
    "--- a/db/schema.sql",
    "+++ /dev/null",
    "@@ -1,2 +0,0 @@",
    "--- users table",
    "----",
    "diff --git a/loop.c b/loop.c",
    "--- a/loop.c",
    "+++ b/loop.c",
    "@@ -1,0 +1,1 @@",
    "+++i;"
  ].join("\n");
  const html = renderToStaticMarkup(createElement(InlineDiff, { diff, workspaceRoot: undefined, onOpenFile: null }));
  assert.deepEqual([...html.matchAll(/title="(?!@@)([^"]*)"/g)].map((match) => match[1]), ["db/schema.sql", "loop.c"]);
  assert.deepEqual([...html.matchAll(/>\+(\d+)<\/span> <span[^>]*>−(\d+)</g)].map((match) => [match[1], match[2]]), [["0", "2"], ["1", "0"]]);
});
