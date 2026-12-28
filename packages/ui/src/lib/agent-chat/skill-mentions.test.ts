import test from "node:test";
import assert from "node:assert/strict";

import { skillMentionsInText } from "./skill-mentions.ts";

/**
 * the `$skill` tokeniser. It was lost when the client store's
 * `slash-commands.logic.ts` was deleted  (the
 * finding went from "dead code" to "absent"); it lives in `skill-mentions.ts`
 * now, and the timeline re-runs it over a sent message so a mention renders as
 * a chip rather than as raw `$name`.
 */

test("known $skill mentions are found in order, deduped", () => {
  assert.deepEqual(
    skillMentionsInText("run $review then $deploy and $review again", ["review", "deploy"]),
    ["review", "deploy"]
  );
});

test("an UNKNOWN mention stays literal — it is not a chip", () => {
  // The send path leaves `$foo` literal; the timeline must agree.
  assert.deepEqual(skillMentionsInText("try $nope", ["review"]), []);
});

test("a mention must start a token, so an email or a path is not one", () => {
  assert.deepEqual(skillMentionsInText("mail me@$review.com", ["review"]), []);
  assert.deepEqual(skillMentionsInText("$review at the start", ["review"]), ["review"]);
  assert.deepEqual(skillMentionsInText("and\n$review on a new line", ["review"]), ["review"]);
});

test("matching is case-insensitive but the text's own spelling is returned", () => {
  assert.deepEqual(skillMentionsInText("$Review it", ["review"]), ["Review"]);
});

test("any currency symbol opens a mention, as the composer trigger does", () => {
  assert.deepEqual(skillMentionsInText("run €review", ["review"]), ["review"]);
});

test("dots and dashes are part of a skill name", () => {
  assert.deepEqual(skillMentionsInText("$my-skill.v2 now", ["my-skill.v2"]), ["my-skill.v2"]);
});

test("a plugin's `plugin:skill`, dotted plugin names included, is one mention — as the daemon dispatches it", () => {
  const known = ["dot.plug:my-folder", "toolbox:lint", "review"];
  assert.deepEqual(skillMentionsInText("run $toolbox:lint then $dot.plug:my-folder", known), [
    "toolbox:lint",
    "dot.plug:my-folder"
  ]);
  // Never a shorter name inside it: `$review:x` is not `review`.
  assert.deepEqual(skillMentionsInText("$review:x now", known), []);
});

test("`$1.50` and a dot or colon ending a sentence are no mention, as dispatch leaves them literal", () => {
  const known = ["toolbox:lint", "review", "1"];
  assert.deepEqual(skillMentionsInText("costs $1.50 today", known), []);
  assert.deepEqual(skillMentionsInText("use $toolbox:lint.", known), []);
  assert.deepEqual(skillMentionsInText("then $review: done", known), []);
});
