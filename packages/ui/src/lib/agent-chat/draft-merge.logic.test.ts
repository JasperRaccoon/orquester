import assert from "node:assert/strict";
import test from "node:test";
import type { AttachmentRef } from "@orquester/api/agent-chat";
import type { ComposerDraft } from "./composer.logic";
import { caretAfterChange, mergeDrafts } from "./draft-merge.logic";

const draft = (text: string, attachments: AttachmentRef[] = [], quotes: ComposerDraft["quotes"] = []): ComposerDraft => ({ text, attachments, ...(quotes.length > 0 ? { quotes } : {}) });
const image = (id: string): AttachmentRef => ({ type: "image", id, name: `${id}.png`, mimeType: "image/png", sizeBytes: 1, path: `/t/${id}.png` });

test("texts changed on two devices keep every word", () => {
  const cases: [why: string, base: string, local: string, remote: string, merged: string][] = [
    ["only here", "fix", "fix it", "fix", "fix it"],
    ["only there", "fix", "fix", "fix it", "fix it"],
    ["different places", "one two three", "one two three four", "zero one two three", "zero one two three four"],
    ["one is ahead of the other", "fix", "fix the bug", "fix the", "fix the bug"],
    ["sent there, more typed here", "sent", "sent and more", "", " and more"],
    ["the same place, differently", "", "from the phone", "from the desk", "from the desk\n\nfrom the phone"]
  ];
  for (const [why, base, local, remote, merged] of cases) {
    assert.equal(mergeDrafts(draft(base), draft(local), draft(remote)).text, merged, why);
  }
});

test("files and quotes added on one device join the other's, and removed ones stay removed", () => {
  const quote = (id: string) => ({ id, text: id });
  const added = mergeDrafts(draft("look"), draft("look here"), draft("look", [image("a")], [quote("q")]));
  assert.deepEqual(added, draft("look here", [image("a")], [quote("q")]));
  const removed = mergeDrafts(draft("x", [image("a")], [quote("q"), quote("r")]), draft("x", [image("a")], [quote("q"), quote("r"), quote("s")]), draft("x", [], [quote("r")]));
  assert.deepEqual(removed, draft("x", [], [quote("r"), quote("s")]));
});

test("images added on both devices keep the number their text gives them", () => {
  const merged = mergeDrafts(draft(""), draft("phone [Image #1]", [image("p")]), draft("desk [Image #1]", [image("d")]));
  assert.deepEqual(merged.attachments.map(({ id }) => id), ["d", "p"]);
  assert.match(merged.text, /desk \[Image #1\]\s+phone \[Image #2\]/);
});

test("the caret stays where the user was writing", () => {
  assert.equal(caretAfterChange("hello world", "well, hello world", 5), 11);
  assert.equal(caretAfterChange("hello", "hello world", 2), 2);
  assert.equal(caretAfterChange("one old three", "one new three", 6), 7);
});
