/**
 * Automated workflows — what "New workflow" and the empty state's starters
 * send to `POST /api/workflows`.
 *
 * The starter templates are the owner's own examples, built by
 * `buildTemplate` in `@orquester/api`, created DISABLED so
 * nothing runs before the user has read them, in the creating browser's time
 * zone.
 */

import { buildTemplate, type CreateWorkflowRequest, type WorkflowProject, type WorkflowTemplateId } from "@orquester/api";

import { withLiveChainModels } from "./chain-models";

export type { WorkflowTemplateId };

export interface WorkflowTemplateInfo {
  id: WorkflowTemplateId;
  title: string;
  /** One line under the title. */
  description: string;
}

export const WORKFLOW_TEMPLATES: readonly WorkflowTemplateInfo[] = [
  {
    id: "nightly-agent",
    title: "Nightly agent task",
    description: "Run an agent on this project every night."
  },
  {
    id: "jira-fixer",
    title: "Jira ticket fixer",
    description: "Pick up a ticket, fix it with an agent, report back."
  },
  {
    id: "release-reviewer",
    title: "Release-tag reviewer",
    description: "Review what changed whenever a new tag is pushed."
  }
];

/** The zone this browser is in (a new workflow's schedules default to it). */
export function browserTimeZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

/**
 * A blank workflow: its name, its project, one manual trigger the daemon names
 * and places, and this browser's time zone (a schedule added later reads in it).
 */
export function blankWorkflowRequest(
  name: string,
  project: WorkflowProject,
  timezone: string = browserTimeZone()
): CreateWorkflowRequest {
  return {
    name: name.trim() || "Untitled workflow",
    project,
    settings: { timezone },
    nodes: [{ type: "trigger.manual", config: {} }],
    autoLayout: true
  };
}

/**
 * What a starter template creates: the template's whole graph for an existing
 * project. A temporary project gets the same graph, re-pointed at it. Each
 * agent block's models are resolved against this client's live catalogue,
 * so a template never names a
 * slug the host does not list (`withLiveChainModels`).
 */
export function createFromTemplate(
  id: WorkflowTemplateId,
  project: WorkflowProject,
  timezone: string = browserTimeZone()
): CreateWorkflowRequest {
  const projectPath = project.kind === "existing" ? project.projectPath : "";
  const request = withLiveChainModels(buildTemplate(id, { projectPath, timezone }));
  return project.kind === "existing" ? request : { ...request, project };
}
