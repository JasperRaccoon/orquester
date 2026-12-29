/**
 * Reading the shared workflow guide (`@orquester/api` guide.ts) in the editor:
 * its items and sections by name, and those about what a block outputs.
 */

import { WORKFLOW_BLOCK_GUIDES, type WorkflowGuideItem, type WorkflowGuideSection, type WorkflowNodeType } from "@orquester/api";

/** The text of the guide item called `term`, if the list has one. */
export function guideItemText(items: readonly WorkflowGuideItem[], term: string): string | undefined {
  return items.find((item) => item.term === term)?.text;
}

/** The sections of a block type's guide that say what it outputs (its input, result, response…). */
const BLOCK_OUTPUT_GUIDE_TITLES: Partial<Record<WorkflowNodeType, readonly string[]>> = {
  "trigger.manual": ["Input"],
  agent: ["Output"],
  code: ["Result"],
  shell: ["Result"],
  http: ["Response"],
  if: ["Branching"],
  switch: ["Routing"],
  merge: ["Joining"],
  stop: ["Ending"],
  wait: ["Waiting"],
  workflow: ["Child run"]
};

/** The guide sections about what a block of `type` outputs (none for a type the guide has nothing on). */
export function blockOutputGuide(type: WorkflowNodeType): readonly WorkflowGuideSection[] {
  const titles = BLOCK_OUTPUT_GUIDE_TITLES[type] ?? [];
  return WORKFLOW_BLOCK_GUIDES[type].filter((section) => titles.includes(section.title));
}

/** One section of a block type's guide, by title. */
export function blockGuideSection(type: WorkflowNodeType, title: string): WorkflowGuideSection | undefined {
  return WORKFLOW_BLOCK_GUIDES[type].find((section) => section.title === title);
}

/** The sections of a block type's guide with these titles, in the order asked. */
export function blockGuideSections(type: WorkflowNodeType, ...titles: string[]): WorkflowGuideSection[] {
  return titles.flatMap((title) => blockGuideSection(type, title) ?? []);
}
