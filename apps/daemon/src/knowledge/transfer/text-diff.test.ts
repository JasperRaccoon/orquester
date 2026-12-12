import assert from "node:assert/strict";
import { test } from "node:test";
import { KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, type KnowledgeTextDiff } from "@orquester/api";

import { paragraphDiff } from "./text-diff.ts";

const doc = (...paragraphs: string[]): string => paragraphs.join("\n\n");

/** Both texts rebuilt from the diff (same paragraphs taken from `before` / `after`, which the tests write with plain "\n\n"). */
function sides(diff: KnowledgeTextDiff, before: string, after: string): { before: string; after: string } {
  const a = before === "" ? [] : before.split("\n\n");
  const b = after === "" ? [] : after.split("\n\n");
  const left: string[] = [];
  const right: string[] = [];
  for (const part of diff.parts) {
    if (part.kind === "same") {
      for (let i = 0; i < part.paragraphs; i++) {
        left.push(a[left.length]!);
        right.push(b[right.length]!);
      }
    } else if (part.kind === "removed") {
      left.push(...part.text.split("\n\n"));
    } else {
      right.push(...part.text.split("\n\n"));
    }
  }
  return { before: left.join("\n\n"), after: right.join("\n\n") };
}

const changedChars = (diff: KnowledgeTextDiff): number => diff.parts.reduce((sum, part) => sum + (part.kind === "same" ? 0 : part.text.length), 0);

test("identical texts are one run of the same paragraphs, whatever their line endings and trailing spaces", () => {
  assert.deepEqual(paragraphDiff("One.\r\n\r\nTwo  \r\n\r\n\r\nThree.\n", "One.\n\nTwo\n \nThree."), { parts: [{ kind: "same", paragraphs: 3 }], truncated: false });
  assert.deepEqual(paragraphDiff("", "\n\n"), { parts: [], truncated: false });
});

test("an inserted paragraph is added between the paragraphs around it", () => {
  assert.deepEqual(paragraphDiff(doc("A", "B", "C"), doc("A", "B", "New", "C")), {
    parts: [{ kind: "same", paragraphs: 2 }, { kind: "added", text: "New" }, { kind: "same", paragraphs: 1 }],
    truncated: false
  });
});

test("a deleted paragraph is removed; text added to an empty body is all added", () => {
  assert.deepEqual(paragraphDiff(doc("A", "B", "C"), doc("B", "C")), {
    parts: [{ kind: "removed", text: "A" }, { kind: "same", paragraphs: 2 }],
    truncated: false
  });
  assert.deepEqual(paragraphDiff("", doc("A", "B")), { parts: [{ kind: "added", text: "A\n\nB" }], truncated: false });
});

test("a replaced stretch shows its removed paragraphs, then its added ones, each run as one part", () => {
  assert.deepEqual(paragraphDiff(doc("A", "B", "C", "D"), doc("A", "X", "Y", "D")), {
    parts: [{ kind: "same", paragraphs: 1 }, { kind: "removed", text: "B\n\nC" }, { kind: "added", text: "X\n\nY" }, { kind: "same", paragraphs: 1 }],
    truncated: false
  });
});

test("changes apart from each other are separate stretches with the unchanged paragraphs between them counted", () => {
  const before = doc("A", "B", "C", "D", "E", "F");
  const after = doc("A", "X", "C", "D", "E", "Y", "F", "Z");
  const diff = paragraphDiff(before, after);
  assert.deepEqual(diff.parts, [
    { kind: "same", paragraphs: 1 },
    { kind: "removed", text: "B" },
    { kind: "added", text: "X" },
    { kind: "same", paragraphs: 3 },
    { kind: "added", text: "Y" },
    { kind: "same", paragraphs: 1 },
    { kind: "added", text: "Z" }
  ]);
  assert.deepEqual(sides(diff, before, after), { before, after });
});

test("past maxChars the diff is cut at a paragraph boundary, in order, and says so", () => {
  const removed = ["r".repeat(40), "s".repeat(40)];
  const added = ["a".repeat(40), "b".repeat(40), "c".repeat(40)];
  const diff = paragraphDiff(doc("Keep", ...removed, "End"), doc("Keep", ...added, "End"), 150);
  assert.equal(diff.truncated, true);
  assert.deepEqual(diff.parts, [
    { kind: "same", paragraphs: 1 },
    { kind: "removed", text: removed.join("\n\n") },
    { kind: "added", text: added[0] }
  ]);
  assert.ok(changedChars(diff) <= 150);

  const fits = paragraphDiff(doc("Keep", ...removed, "End"), doc("Keep", ...added, "End"), 82 + 124);
  assert.equal(fits.truncated, false);
});

test("a paragraph longer than maxChars is cut at a word, never past the limit", () => {
  const diff = paragraphDiff("", "word ".repeat(100).trim(), 23);
  assert.deepEqual(diff, { parts: [{ kind: "added", text: "word word word word" }], truncated: true });
});

test("large documents: a few scattered edits are found exactly, and a full rewrite is shown as replaced", () => {
  const paragraphs = Array.from({ length: 5_000 }, (_, i) => `Paragraph ${i}: ${"lorem ipsum ".repeat(3)}`.trim());
  const before = doc(...paragraphs);
  const edited = [...paragraphs];
  edited[100] = "Edited one.";
  edited.splice(2_500, 1);
  edited.splice(4_000, 0, "Inserted one.");
  const after = doc(...edited);
  const diff = paragraphDiff(before, after, Number.POSITIVE_INFINITY);
  assert.deepEqual(
    diff.parts.filter((part) => part.kind !== "same"),
    [
      { kind: "removed", text: paragraphs[100] },
      { kind: "added", text: "Edited one." },
      { kind: "removed", text: paragraphs[2_500] },
      { kind: "added", text: "Inserted one." }
    ]
  );
  assert.deepEqual(sides(diff, before, after), { before, after });

  // Every other paragraph changed: thousands of edits, past what the search looks for.
  const rewritten = doc(...paragraphs.map((paragraph, i) => (i % 2 === 0 ? `${paragraph} (rewritten)` : paragraph)));
  const replaced = paragraphDiff(before, rewritten, Number.POSITIVE_INFINITY);
  assert.deepEqual(sides(replaced, before, rewritten), { before, after: rewritten });
  const capped = paragraphDiff(before, rewritten);
  assert.equal(capped.truncated, true);
  assert.ok(changedChars(capped) <= KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS);
});
