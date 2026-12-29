import assert from "node:assert/strict";
import { test } from "node:test";
import { readParquetWindow } from "./parquet.ts";

/** One column `text` with one row: 499 times `a`, an emoji, `b` (pyarrow, snappy). */
const LONG_CELL =
  "UEFSMRUAFfgHFUwsFQIVABUGFQYcAAAA/AMQ+AEAAGH+AQD+AQD+AQD+AQD+AQD+AQD+AQDGAQAQ8J+YgGIVBBksNQAYBnNjaGVtYRUCABUMJQAYBHRleHQlAEwcAAAAFgIZHBkcJgAcFQwZJQYAGRgEdGV4dBUCFgIWoAgWdCYISRwVABUAFQIAPBbwBxkGGQYAAAAWoAgWAiYIFnQAKCBwYXJxdWV0LWNwcC1hcnJvdyB2ZXJzaW9uIDI1LjAuMBkcHAAAAIkAAABQQVIx";

test("a long cell is never cut inside a character", async () => {
  const bytes = new Uint8Array(Buffer.from(LONG_CELL, "base64")).buffer;
  const window = await readParquetWindow("long-cell", {}, { key: "test:long-cell", open: async () => bytes, mtimeMs: async () => 0 });
  assert.deepEqual(window.rows, [[`${"a".repeat(499)}…`]], window.reason);
});
