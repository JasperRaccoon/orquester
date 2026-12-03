/**
 * Knowledge Graph linking — the prompts of a graph other than the root graph (spec
 * docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Indexing prompts").
 *
 * myKG reads its prompts from its installed package, and the shared runtime carries ONE overlay of
 * them (`install/overlay.ts`, `../mykg-prompts/<line>/`), written for the root graph's subject:
 * saved posts about SaaS, mobile apps, SEO, AI search and paid ads. A graph about anything else
 * (legal documents, say) indexed with them would be pushed towards tactics, tools and metrics.
 *
 * So every other graph's worker chats are shown a **subject-neutral** version of each overlaid
 * prompt (`../mykg-neutral-prompts/<line>/`, same paths, same output contract, no domain wording,
 * no suggested types) with the graph's own **subject** in it: a few lines the user wrote saying
 * what the material is and what is worth modelling. The swap happens in what the inbox broker
 * shows (`InboxBrokerOptions.systemPromptFor`), never in the runtime: task files, task ids and
 * myKG's answer cache are untouched, and nothing is reinstalled.
 *
 * A task's system prompt is the overlaid prompt, sometimes followed by blocks myKG appends (a
 * schema lock, the schema): the overlaid text is recognised as the prompt's start (myKG trims its
 * trailing whitespace) and replaced; whatever follows is kept. A prompt that starts with none of
 * the overlaid texts (myKG's generic repair prompts, a newer myKG's) is shown as it is.
 */

import { readFileSync, readdirSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";

import { MYKG_PROMPTS_ROOT } from "../install/overlay.ts";

/** `apps/daemon/src/knowledge/mykg-neutral-prompts/`: subject-neutral versions of the overlay, by myKG minor line. */
export const MYKG_NEUTRAL_PROMPTS_ROOT = fileURLToPath(new URL("../mykg-neutral-prompts/", import.meta.url));

/** Where a neutral prompt takes the graph's subject: a paragraph of its own. */
export const SUBJECT_PLACEHOLDER = "{{SUBJECT}}";

/** One overlaid prompt and its neutral version, both without trailing whitespace. */
export interface NeutralPromptPair {
  file: string;
  overlay: string;
  neutral: string;
}

function textFiles(root: string): string[] {
  const out: string[] = [];
  const walk = (dir: string): void => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) walk(path);
      else if (entry.isFile() && entry.name.endsWith(".txt")) out.push(relative(root, path).split(sep).join("/"));
    }
  };
  walk(root);
  return out.sort();
}

/**
 * Every neutral prompt with the overlaid prompt it stands in for, of every myKG line shipped. A
 * neutral prompt with no overlaid one beside it is left out (it could never be recognised).
 */
export function loadNeutralPromptPairs(overlayRoot: string = MYKG_PROMPTS_ROOT, neutralRoot: string = MYKG_NEUTRAL_PROMPTS_ROOT): NeutralPromptPair[] {
  const pairs: NeutralPromptPair[] = [];
  for (const file of textFiles(neutralRoot)) {
    let overlay: string;
    try {
      overlay = readFileSync(join(overlayRoot, ...file.split("/")), "utf8");
    } catch {
      continue;
    }
    pairs.push({ file, overlay: overlay.trimEnd(), neutral: readFileSync(join(neutralRoot, ...file.split("/")), "utf8").trimEnd() });
  }
  // The longest overlaid text first: one prompt that starts like another is matched as itself.
  return pairs.sort((a, b) => b.overlay.length - a.overlay.length);
}

let shipped: NeutralPromptPair[] | null = null;

/** The subject as the paragraph a neutral prompt carries; "" for no subject. */
function subjectParagraph(subject: string): string {
  const lines = subject
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (lines.length === 0) return "";
  return `The user describes this knowledge base as follows:\n\n${lines.map((line) => `  ${line}`).join("\n")}`;
}

/** A neutral prompt with the subject in its place (the placeholder's paragraph goes when there is none). */
export function fillSubject(neutral: string, subject: string): string {
  const paragraph = subjectParagraph(subject);
  if (paragraph.length > 0) return neutral.split(SUBJECT_PLACEHOLDER).join(paragraph);
  return neutral.split(`${SUBJECT_PLACEHOLDER}\n\n`).join("").split(`\n\n${SUBJECT_PLACEHOLDER}`).join("").split(SUBJECT_PLACEHOLDER).join("");
}

/**
 * The system prompt a worker chat is shown for a task of a graph with this subject, given the one
 * myKG wrote: the neutral version of the overlaid prompt it starts with, the subject filled in, and
 * whatever myKG appended after it; `system` itself when it starts with no overlaid prompt.
 */
export function graphSystemPrompt(system: string, subject: string, pairs?: readonly NeutralPromptPair[]): string {
  const known = pairs ?? (shipped ??= loadNeutralPromptPairs());
  for (const pair of known) {
    if (pair.overlay.length > 0 && system.startsWith(pair.overlay)) return `${fillSubject(pair.neutral, subject)}${system.slice(pair.overlay.length)}`;
  }
  return system;
}
