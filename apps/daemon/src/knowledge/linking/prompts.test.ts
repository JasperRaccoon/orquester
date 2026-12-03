/**
 * Knowledge Graph linking — a graph other than the root graph is indexed with subject-neutral
 * prompts and its own subject (multiple graphs spec, "Indexing prompts"): the overlaid prompt a
 * myKG task starts with is swapped, what myKG appended is kept, anything else is left alone.
 */

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";

import { MYKG_PROMPTS_ROOT, overlayFiles } from "../install/overlay.ts";
import { MYKG_LINE } from "../install/pins.ts";
import { graphSystemPrompt, loadNeutralPromptPairs, SUBJECT_PLACEHOLDER } from "./prompts.ts";

const SUBJECT = "Legal documents of my company: contracts, bylaws.\nParties, obligations, dates, amounts.";

test("every overlaid prompt of the shipped myKG line has a neutral version that takes the graph's subject", async () => {
  const pairs = loadNeutralPromptPairs();
  const overlaid = await overlayFiles(MYKG_LINE);
  assert.deepEqual(pairs.map((pair) => pair.file).sort(), overlaid.map((file) => `${MYKG_LINE}/${file}`).sort());
  for (const pair of pairs) assert.ok(pair.neutral.includes(SUBJECT_PLACEHOLDER), `${pair.file} has a place for the subject`);
});

test("a task's prompt starts with the overlaid text: it is shown as the neutral prompt with the subject, and what myKG appended stays", async () => {
  const overlay = await readFile(join(MYKG_PROMPTS_ROOT, MYKG_LINE, "pass2", "system.txt"), "utf8");
  // myKG trims the prompt's end and appends the schema it locked.
  const appended = "\n\n## SCHEMA LOCK\nTypes: Party, Obligation";
  const shown = graphSystemPrompt(`${overlay.trimEnd()}${appended}`, SUBJECT);

  assert.ok(shown.endsWith(appended), "myKG's own blocks are kept");
  assert.ok(shown.includes("The user describes this knowledge base as follows:\n\n  Legal documents of my company: contracts, bylaws.\n  Parties, obligations, dates, amounts."));
  assert.ok(!shown.includes(SUBJECT_PLACEHOLDER));
  assert.ok(!/SaaS|paid ads|Ahrefs|@om_patel5/.test(shown), "none of the root graph's subject is left");
  // The output contract is the overlaid prompt's own.
  for (const line of ['Return a single JSON object with exactly two keys: "nodes" and "edges".', "PRIOR NODES (when provided)"]) assert.ok(shown.includes(line), line);

  // No subject: the neutral prompt alone, with no gap where the subject would be.
  const bare = graphSystemPrompt(overlay.trimEnd(), "  \n ");
  assert.ok(!bare.includes(SUBJECT_PLACEHOLDER) && !bare.includes("The user describes"));
  assert.ok(!bare.includes("\n\n\n\n"));
});

test("a prompt that starts with no overlaid text (myKG's repair prompts, a newer myKG's) is shown as it is", () => {
  const repair = "Your previous answer was not valid JSON. Return only the corrected JSON.";
  assert.equal(graphSystemPrompt(repair, SUBJECT), repair);
});
