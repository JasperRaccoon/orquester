import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { dayLabel, previewText } from "./history-format";

describe("previewText", () => {

  it("never ends on half a surrogate pair", () => {
    const text = `${"a".repeat(499)}😀${"b".repeat(10)}`;
    const preview = previewText(text);
    assert.ok(preview.startsWith("a".repeat(499)), "the preview retains the original text");
    assert.doesNotMatch(preview, /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/u);
  });
});

describe("dayLabel", () => {
  const now = new Date(2026, 0, 1, 0, 5);
  const at = (...parts: [number, number, number, number, number]): string => dayLabel(new Date(...parts).toISOString(), now);

  it("goes by the calendar day, across midnight and the new year", () => {
    assert.equal(at(2026, 0, 1, 0, 1), "Today");
    assert.equal(at(2025, 11, 31, 23, 59), "Yesterday");
    assert.equal(at(2025, 11, 30, 23, 59), "Tue 30 Dec 2025");
  });

  it("heads nothing for a stamp that is no date", () => {
    assert.equal(dayLabel("soon", now), "");
  });
});
