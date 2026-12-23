/**
 * The Automated workflows panel as drawn: search, New workflow and the
 * All | This project | Running switch at the top, the workflows scrolling
 * between (with a line on what needs a look when the list is long), the
 * panel's notice (a failure, or an overlap skip's "Run anyway") above the
 * foot, and the secrets pinned at the bottom.
 *
 * `WorkflowsPanel` owns the store, the dialogs, the tabs and the shared clock.
 */

import React from "react";
import { Bot, KeyRound, Loader2, Play, Plus, Tag, Ticket } from "lucide-react";

import type { WorkflowSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import type { WorkflowListFilter } from "../../../lib/workflows/format";
import type { WorkflowRunsList, WorkflowsNotice } from "../../../lib/workflows/store";
import { WORKFLOW_TEMPLATES, type WorkflowTemplateId } from "../../../lib/workflows/templates";
import { Button } from "../../ui/button";
import { StatusGlyph } from "../../workflows/runs/shared";
import { RailEmptyState, RailLoading, RailNotice, RailSearchInput, RailSectionLabel, RailSegmented, type RailSegmentOption } from "../primitives";
import { WorkflowCard } from "./WorkflowCard";

export interface WorkflowCardActions {
  toggleExpanded: (workflow: WorkflowSummary) => void;
  setEnabled: (workflow: WorkflowSummary, enabled: boolean) => void;
  run: (workflow: WorkflowSummary) => void;
  edit: (workflow: WorkflowSummary) => void;
  openRun: (workflow: WorkflowSummary, runId: string) => void;
  duplicate: (workflow: WorkflowSummary) => void;
  remove: (workflow: WorkflowSummary) => void;
  retryRuns: (workflow: WorkflowSummary) => void;
}

export interface WorkflowsPanelViewProps {
  variant: "docked" | "sheet";
  query: string;
  onQueryChange: (query: string) => void;
  filter: WorkflowListFilter;
  onFilterChange: (filter: WorkflowListFilter) => void;
  /** A project is open: "This project" and the starters are offered. */
  projectAvailable: boolean;
  /** What the filter and the search leave, in order. */
  workflows: readonly WorkflowSummary[];
  /** How many workflows the daemon has at all (0 → the designed empty state). */
  total: number;
  /** How many of them run now (the Running switch's count). */
  runningCount: number;
  status: "loading" | "loaded" | "error";
  loadError: string | null;
  onRetry: () => void;
  now: number;
  expandedId: string | null;
  /** The expanded card's last runs. */
  expandedRuns: WorkflowRunsList | null;
  startingIds: ReadonlySet<string>;
  editDisabledReason: string | null;
  actions: WorkflowCardActions;
  notice: WorkflowsNotice | null;
  onNoticeAction: () => void;
  onDismissNotice: () => void;
  onNew: () => void;
  onSecrets: () => void;
  onTemplate: (id: WorkflowTemplateId) => void;
  /** The starter being created, if any. */
  creatingTemplate: WorkflowTemplateId | "blank" | null;
  /** A card's decisions waiting on the user (spec 2026-11-10 §6.4), drawn by the container. */
  renderGates?: (workflow: WorkflowSummary) => React.ReactNode;
}

const TEMPLATE_ICONS: Record<WorkflowTemplateId, typeof Bot> = {
  "nightly-agent-task": Bot,
  "jira-ticket-fixer": Ticket,
  "release-tag-reviewer": Tag
};

export const WorkflowsPanelView: React.FC<WorkflowsPanelViewProps> = (props) => {
  const sheet = props.variant === "sheet";
  const filterOptions: RailSegmentOption<WorkflowListFilter>[] = [
    { id: "all", label: "All", title: "Every workflow on this server" },
    {
      id: "project",
      label: "This project",
      title: props.projectAvailable ? "Workflows that run in this project" : "Open a project to filter by it",
      disabled: !props.projectAvailable
    },
    {
      id: "running",
      label: props.runningCount > 0 ? `Running ${props.runningCount}` : "Running",
      title: "Workflows with a run in progress"
    }
  ];
  const showEmpty = props.status === "loaded" && props.total === 0;

  return (
    // A short (landscape phone) panel scrolls as one: with the search, the
    // filters, a notice and the Secrets row each holding their own height,
    // the list alone would be left a sliver.
    <div className="flex min-h-0 flex-1 flex-col short:overflow-y-auto short:overscroll-contain">
      <div className="shrink-0 space-y-2 px-3 pb-2 pt-1 short:space-y-1.5 short:pb-1.5">
        <div className="flex items-center gap-2">
          <div className="min-w-0 flex-1">
            <RailSearchInput
              value={props.query}
              onChange={props.onQueryChange}
              // Short: the panel title already says what is searched, and at the
              // sidebar's width a longer hint was cut to "Search wo…".
              placeholder="Search…"
              label="Search workflows"
            />
          </div>
          <Button
            type="button"
            variant="secondary"
            onClick={props.onNew}
            title="New workflow"
            className={cn("shrink-0 px-2.5", sheet && "h-10")}
          >
            <Plus size={14} aria-hidden />
            New
            <span className="sr-only"> workflow</span>
          </Button>
        </div>
        <RailSegmented
          label="Which workflows to list"
          options={filterOptions}
          value={props.filter}
          onChange={props.onFilterChange}
        />
      </div>

      {props.workflows.length >= ATTENTION_FROM ? <AttentionLine workflows={props.workflows} sheet={sheet} /> : null}

      <div
        aria-label="Automated workflows"
        aria-busy={props.status === "loading" ? true : undefined}
        className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-1.5 pb-3 short:flex-none short:overflow-visible"
      >
        {props.loadError !== null && props.status === "loaded" ? (
          <div className="px-1.5 pb-1.5">
            <RailNotice onRetry={props.onRetry}>{props.loadError}</RailNotice>
          </div>
        ) : null}

        {props.status === "loading" && props.total === 0 ? (
          <RailLoading label="Loading workflows" />
        ) : props.status === "error" && props.total === 0 ? (
          <RailEmptyState
            title="Couldn't load workflows"
            hint={props.loadError ?? undefined}
            action={
              <Button type="button" size="sm" variant="secondary" onClick={props.onRetry}>
                Retry
              </Button>
            }
          />
        ) : showEmpty ? (
          <StarterEmptyState
            sheet={sheet}
            projectAvailable={props.projectAvailable}
            creating={props.creatingTemplate}
            onBlank={props.onNew}
            onTemplate={props.onTemplate}
          />
        ) : props.workflows.length === 0 ? (
          <RailEmptyState {...filteredEmpty(props.filter, props.query)} />
        ) : (
          props.workflows.map((workflow) => (
            <WorkflowCard
              key={workflow.id}
              workflow={workflow}
              variant={props.variant}
              now={props.now}
              expanded={props.expandedId === workflow.id}
              runs={props.expandedId === workflow.id ? props.expandedRuns : null}
              starting={props.startingIds.has(workflow.id)}
              editDisabledReason={props.editDisabledReason}
              onToggleExpanded={() => props.actions.toggleExpanded(workflow)}
              onToggleEnabled={(enabled) => props.actions.setEnabled(workflow, enabled)}
              onRun={() => props.actions.run(workflow)}
              onEdit={() => props.actions.edit(workflow)}
              onOpenRun={(runId) => props.actions.openRun(workflow, runId)}
              onDuplicate={() => props.actions.duplicate(workflow)}
              onDelete={() => props.actions.remove(workflow)}
              onRetryRuns={() => props.actions.retryRuns(workflow)}
              gates={props.renderGates?.(workflow)}
            />
          ))
        )}
      </div>

      {props.notice !== null ? (
        <NoticeCard notice={props.notice} sheet={sheet} onAction={props.onNoticeAction} onDismiss={props.onDismissNotice} />
      ) : null}

      <div className="shrink-0 px-3 py-2 short:py-1.5">
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={props.onSecrets}
          title="Values your blocks can use without showing them"
          className={cn("w-full min-w-0 justify-start gap-2 px-2 font-normal text-neutral-400", sheet && "h-10")}
        >
          <KeyRound size={13} aria-hidden className="shrink-0" />
          Workflow secrets
        </Button>
      </div>
    </div>
  );
};

function filteredEmpty(filter: WorkflowListFilter, query: string): { title: string; hint?: string } {
  if (query.trim().length > 0) return { title: `No workflows match “${query.trim()}”` };
  if (filter === "project") {
    return { title: "No workflows in this project", hint: "Workflows that run in other projects are under All." };
  }
  if (filter === "running") return { title: "Nothing is running", hint: "A run shows here with the step it is on." };
  return { title: "No workflows" };
}

/** From this many workflows on, the list says what needs a look before it is scrolled. */
const ATTENTION_FROM = 6;

/** "2 need you · 1 failed": each goes to the first such row. Nothing when all is well. */
const AttentionLine: React.FC<{ workflows: readonly WorkflowSummary[]; sheet: boolean }> = ({ workflows, sheet }) => {
  const asking = workflows.filter((workflow) => workflow.activeRuns.some((run) => (run.pendingPersonGates ?? 0) > 0));
  const failed = workflows.filter((workflow) => workflow.activeRuns.length === 0 && workflow.lastRun?.status === "failed");
  if (asking.length === 0 && failed.length === 0) return null;
  const jump = (id: string): void => {
    const row = document.querySelector<HTMLElement>(`[data-workflow-card="${CSS.escape(id)}"]`);
    row?.scrollIntoView({ block: "start", behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
    row?.querySelector<HTMLElement>("button[aria-expanded]")?.focus({ preventScroll: true });
  };
  const linkClass = cn("gap-1.5 px-1.5", sheet && "h-10");
  return (
    <div role="group" aria-label="What needs a look" className="flex shrink-0 items-center gap-1 px-2 pb-1">
      {asking.length > 0 ? (
        <Button type="button" size="sm" variant="ghost" className={cn(linkClass, "text-warn")} onClick={() => jump(asking[0]!.id)}>
          <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-warn" />
          {asking.length} {asking.length === 1 ? "needs" : "need"} you
        </Button>
      ) : null}
      {failed.length > 0 ? (
        <Button type="button" size="sm" variant="ghost" className={cn(linkClass, "text-danger")} onClick={() => jump(failed[0]!.id)}>
          <StatusGlyph icon="failed" size={12} />
          {failed.length} failed
        </Button>
      ) : null}
    </div>
  );
};

/** What a workflow looks like once it has run: the first thing someone new sees of it. */
const SAMPLE_STEPS = [
  { icon: "succeeded", name: "Every night at 02:00", took: "" },
  { icon: "succeeded", name: "Run the tests", took: "1m 12s" },
  { icon: "running", name: "An agent fixes what broke", took: "8m 04s" },
  { icon: "waiting", name: "You approve before it ships", took: "" }
] as const;

/** No workflow yet: what one is, shown; then "Start from scratch", and the three starters. */
const StarterEmptyState: React.FC<{
  sheet: boolean;
  projectAvailable: boolean;
  creating: WorkflowTemplateId | "blank" | null;
  onBlank: () => void;
  onTemplate: (id: WorkflowTemplateId) => void;
}> = ({ sheet, projectAvailable, creating, onBlank, onTemplate }) => (
  <div className="px-1.5 pb-2 pt-4 short:pt-2">
    <h3 className="text-read font-medium text-neutral-50">Work that runs without you</h3>
    <p className="mt-1 text-pretty text-xs leading-5 text-neutral-400">
      A workflow chains agents, scripts and checks. It starts on a schedule, on a git event, or when you press Run, and asks you when it
      needs a decision.
    </p>
    <ol aria-label="An example workflow" className="my-4 rounded-lg bg-neutral-800/30 px-3 py-2 short:hidden">
      {SAMPLE_STEPS.map((step, index) => (
        <li key={step.name} className="relative flex h-8 items-center gap-2.5 text-xs">
          {index > 0 ? <span aria-hidden className="absolute left-[6.5px] top-[-7px] h-3.5 w-px bg-neutral-700" /> : null}
          <span className="flex w-3.5 shrink-0 justify-center">
            <StatusGlyph icon={step.icon} size={13} asks={index === SAMPLE_STEPS.length - 1} />
          </span>
          <span className="min-w-0 flex-1 truncate text-neutral-200">{step.name}</span>
          <span className="shrink-0 tabular-nums text-neutral-500">{step.took}</span>
        </li>
      ))}
    </ol>
    <Button type="button" onClick={onBlank} className={cn("w-full short:mt-3", sheet && "h-10")}>
      <Plus size={14} aria-hidden />
      Start from scratch
    </Button>

    <RailSectionLabel className="mt-5 pb-1 short:mt-3">Or start from one of these</RailSectionLabel>
    <div className="-mx-1.5">
      {WORKFLOW_TEMPLATES.map((template) => {
        const Icon = TEMPLATE_ICONS[template.id];
        return (
          <button
            key={template.id}
            type="button"
            disabled={!projectAvailable || creating !== null}
            title={projectAvailable ? `Create “${template.title}” in this project` : "Open a project to use a starter"}
            onClick={() => onTemplate(template.id)}
            className={cn(
              "flex w-full items-start gap-2.5 rounded-lg px-2 py-2 text-left transition-colors duration-150",
              "can-hover:enabled:hover:bg-neutral-800/50 active:bg-neutral-800/70 disabled:cursor-not-allowed disabled:opacity-50",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
            )}
          >
            <span aria-hidden className="flex h-5 w-4 shrink-0 items-center justify-center text-neutral-400">
              {creating === template.id ? <Loader2 size={14} className="motion-safe:animate-spin" /> : <Icon size={14} />}
            </span>
            <span className="min-w-0 flex-1">
              <span className="block text-ui font-medium text-neutral-100">{template.title}</span>
              <span className="block text-pretty text-xs text-neutral-400">{template.description}</span>
            </span>
          </button>
        );
      })}
    </div>
  </div>
);

/** The panel's notice, above the footer. An overlap skip offers "Run anyway". */
const NoticeCard: React.FC<{
  notice: WorkflowsNotice;
  sheet: boolean;
  onAction: () => void;
  onDismiss: () => void;
}> = ({ notice, sheet, onAction, onDismiss }) => (
  // Capped and scrolling: a long notice on a short (landscape phone) panel
  // would otherwise push the footer rows over the server switcher below.
  <div className="max-h-[40%] shrink-0 overflow-y-auto overscroll-contain px-3 pb-2 short:max-h-none short:overflow-visible">
    <RailNotice tone={notice.tone === "error" ? "danger" : "neutral"} onDismiss={onDismiss}>
      {notice.text}
      {notice.action === "run-anyway" ? (
        <span className="mt-1.5 block">
          <Button type="button" size="sm" variant="secondary" onClick={onAction} className={cn(sheet && "h-10")}>
            <Play size={11} aria-hidden className="fill-current" />
            Run anyway
          </Button>
        </span>
      ) : null}
    </RailNotice>
  </div>
);
