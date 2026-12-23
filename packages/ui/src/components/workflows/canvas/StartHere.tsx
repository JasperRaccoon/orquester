/**
 * What an empty workflow offers: the blocks most often put after a trigger,
 * wired in one press, and the product's starters (`WORKFLOW_TEMPLATES`), which
 * fill the canvas as one undoable step. Both the canvas and the phone's Steps
 * show it; the canvas floats it under the lone trigger.
 */

import React from "react";
import { CalendarClock, Tag, Ticket, type LucideIcon } from "lucide-react";

import { createWorkflowFromRequest, defaultNodeName, WORKFLOW_BLOCK_CATALOG, type Workflow, type WorkflowNodeType } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { accentClass } from "../../../lib/workflows/catalog-ui";
import { createFromTemplate, WORKFLOW_TEMPLATES, type WorkflowTemplateId } from "../../../lib/workflows/templates";
import { blockGlyph } from "../AddBlockMenu";
import { noteSize } from "./note-size";

/** Short names: four sit side by side on a phone. */
const FIRST_STEPS: readonly { type: WorkflowNodeType; label: string }[] = [
  { type: "agent", label: "Agent" },
  { type: "shell", label: "Shell" },
  { type: "http", label: "HTTP" },
  { type: "if", label: "If" }
];

const TEMPLATE_ICONS: Record<WorkflowTemplateId, LucideIcon> = {
  "nightly-agent-task": CalendarClock,
  "jira-ticket-fixer": Ticket,
  "release-tag-reviewer": Tag
};

/**
 * Whether a starter may take the draft's place: there is nothing in it to lose.
 * No block at all, or the manual trigger a new workflow starts with, as it came.
 */
export function offersStarters(draft: Pick<Workflow, "nodes" | "edges" | "pinned">): boolean {
  const blocks = draft.nodes.filter((node) => node.type !== "note");
  if (draft.edges.length > 0 || blocks.length > 1) return false;
  const [only] = blocks;
  if (!only) return true;
  const { id, type, name, position: _position, config, ...settings } = only;
  const set = [...Object.values(settings), ...Object.values(config), draft.pinned?.[id]];
  return (
    type === "trigger.manual" &&
    name === defaultNodeName(type, []) &&
    set.every((value) => value === undefined || value === false || (Array.isArray(value) && value.length === 0))
  );
}

/** A starter's blocks in the empty draft, under its notes; its name, project and settings stay as they are. */
export function applyStarter(draft: Workflow, id: WorkflowTemplateId, mintId: () => string): Workflow {
  if (!offersStarters(draft)) return draft;
  const starter = createWorkflowFromRequest(createFromTemplate(id, draft.project, draft.settings.timezone), { mintId, now: () => new Date() });
  const notes = draft.nodes.filter((node) => node.type === "note");
  const top = Math.min(...starter.nodes.map((node) => node.position.y));
  const below = notes.length > 0 ? Math.max(...notes.map((note) => note.position.y + noteSize(note).height)) + 48 - top : 0;
  const nodes = starter.nodes.map((node) => ({ ...node, position: { x: node.position.x, y: node.position.y + below } }));
  return { ...draft, nodes: [...notes, ...nodes], edges: starter.edges };
}

const FOCUS = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/** The first steps, in one press each. */
export const FirstSteps: React.FC<{ onPick: (type: WorkflowNodeType) => void; className?: string }> = ({ onPick, className }) => (
  <div role="group" aria-label="Add the first step" className={cn("grid grid-cols-4 gap-1.5", className)}>
    {FIRST_STEPS.map(({ type, label }) => (
      <button
        key={type}
        type="button"
        title={WORKFLOW_BLOCK_CATALOG[type].description}
        onClick={() => onPick(type)}
        className={cn(
          "flex min-w-0 flex-col items-center gap-2 rounded-lg bg-neutral-800/50 px-1 pb-2 pt-3 text-xs font-medium text-neutral-200",
          "transition-[background-color,transform] duration-150 active:scale-[0.98] can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50 motion-reduce:transition-none",
          accentClass(type),
          FOCUS
        )}
      >
        <span aria-hidden className="text-[rgb(var(--wf-accent))]">
          {blockGlyph(type, undefined, 18)}
        </span>
        <span className="max-w-full truncate">{label}</span>
      </button>
    ))}
  </div>
);

/** The starters, each with a line of what it does. */
export const Starters: React.FC<{ onPick: (id: WorkflowTemplateId) => void; className?: string }> = ({ onPick, className }) => (
  <div role="group" aria-label="Starters" className={className}>
    {WORKFLOW_TEMPLATES.map((template) => {
      const Icon = TEMPLATE_ICONS[template.id];
      return (
        <button
          key={template.id}
          type="button"
          onClick={() => onPick(template.id)}
          className={cn(
            "flex w-full items-center gap-3 rounded-lg px-2 py-1.5 text-left transition-colors duration-150 active:bg-neutral-800 can-hover:hover:bg-neutral-800/70 coarse:min-h-14",
            FOCUS
          )}
        >
          <Icon size={16} aria-hidden className="shrink-0 text-neutral-400" />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-ui text-neutral-100 coarse:text-sm">{template.title}</span>
            <span className="block truncate text-xs text-neutral-400">{template.description}</span>
          </span>
        </button>
      );
    })}
  </div>
);

/** Under the lone trigger of an empty canvas. */
export const StartHere: React.FC<{
  onPickStep: (type: WorkflowNodeType) => void;
  /** Null: the draft holds something a starter would replace (`offersStarters`). */
  onPickStarter: ((id: WorkflowTemplateId) => void) | null;
}> = ({ onPickStep, onPickStarter }) => (
  <div className="pointer-events-none absolute inset-x-3 bottom-3 top-[calc(50%+4rem)] z-[5] flex items-start justify-center short:hidden">
    <section
      aria-label="Start here"
      className="pointer-events-auto max-h-full w-full max-w-[400px] animate-rise overflow-y-auto rounded-xl border border-neutral-800 bg-neutral-900 p-3 shadow-lg motion-reduce:animate-none"
    >
      <h2 className="px-1 pb-2 text-ui font-medium text-neutral-100">What happens next?</h2>
      <FirstSteps onPick={onPickStep} />
      {onPickStarter ? (
        <>
          <p className="px-1 pb-1 pt-3 text-xs font-medium text-neutral-400">Or begin with a whole workflow</p>
          <Starters onPick={onPickStarter} />
        </>
      ) : null}
    </section>
  </div>
);
