/**
 * The block inspector: the selected block's name (a
 * rename rewrites every `{{nodes.Old…}}` reference) and what it is — its
 * type, a one-line summary of its settings, and (behind the (i)) the full
 * description, its output and how to reference it —, its problems in a
 * compact bar (picking one opens and focuses its field), and two tabs:
 * Settings (a form per type, then "Run behaviour") and Data (how to use its
 * output, the latest run's input/output, the pinned output, Test block). With
 * several blocks selected it offers what applies to all of them; with none,
 * the workflow's own problems and how to start.
 */

import React, { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { AlertCircle, AlertTriangle, ChevronDown, Copy, Info, Pin, Power, Trash2, X } from "lucide-react";

import {
  isTriggerType,
  WORKFLOW_BLOCK_CATALOG,
  WORKFLOW_NODE_NAME_PATTERN,
  type Workflow,
  type WorkflowNode,
  type WorkflowProblem
} from "@orquester/api";

import { useMediaQuery } from "../../../hooks/use-media-query";
import { cn } from "../../../lib/cn";
import { isComposingKey } from "../../../lib/ime";
import { blockAgent, blockTitle, nodeSummary, type NodeSummaryContext } from "../../../lib/workflows/catalog-ui";
import type { WorkflowEditor } from "../../../lib/workflows/editor-store";
import { completionScopeFor } from "../../../lib/workflows/inspector-autocomplete";
import { outputReference } from "../../../lib/workflows/inspector-data";
import { BlockTile } from "../AddBlockMenu";
import { Badge } from "../../ui/badge";
import { Kbd } from "../../ui/kbd";
import { usePhoneLayout } from "../phone/phone-context";
import {
  CopyChip,
  FOCUS_RING,
  HelpTip,
  IconButton,
  ProblemBadge,
  ReadOnlyFieldset,
  Segmented,
  SmallButton,
  type ProblemCounts
} from "../ui/controls";
import { BlockGuide } from "../ui/GuideText";
import { AgentSettings } from "./AgentSettings";
import { CommonSettings } from "./CommonSettings";
import { DataTab } from "./DataTab";
import { GroupLabel, Hint } from "./form";
import {
  IfSettings,
  MergeSettings,
  NoteSettings,
  StopSettings,
  SubWorkflowSettings,
  SwitchSettings,
  WaitSettings
} from "./FlowSettings";
import { GateSettings } from "./GateSettings";
import { InspectorContext, problemText, useInspector, useNodeSetter, type InspectorContextValue, type InspectorReveal } from "./inspector-context";
import { CodeSettings, HttpSettings, ShellSettings } from "./ProcessSettings";
import { GitSettings, ManualSettings, ScheduleSettings } from "./TriggerSettings";

export interface InspectorProps {
  editor: WorkflowEditor;
  workflow: Workflow;
  selectedIds: readonly string[];
  problems: readonly WorkflowProblem[];
  readOnly: boolean;
  projectPath: string;
  secretNames: readonly string[];
  onOpenSecrets: () => void;
  onOpenRun: (runId: string) => void;
  onClose: () => void;
  onDeleteSelection: () => void;
  onDuplicateSelection: () => void;
  onToggleDisabled: () => void;
  onSelectNode: (nodeId: string) => void;
  /** Labels for the one-line summary under the name (agent and model names…); the canvas's. */
  summaryContext?: NodeSummaryContext;
}

const SEVERITY_ICON = { error: AlertCircle, warning: AlertTriangle, info: Info } as const;

function SettingsFor({ type }: { type: WorkflowNode["type"] }): React.ReactElement | null {
  switch (type) {
    case "agent":
      return <AgentSettings />;
    case "code":
      return <CodeSettings />;
    case "shell":
      return <ShellSettings />;
    case "http":
      return <HttpSettings />;
    case "if":
      return <IfSettings />;
    case "switch":
      return <SwitchSettings />;
    case "merge":
      return <MergeSettings />;
    case "stop":
      return <StopSettings />;
    case "wait":
      return <WaitSettings />;
    case "gate":
      return <GateSettings />;
    case "workflow":
      return <SubWorkflowSettings />;
    case "note":
      return <NoteSettings />;
    case "trigger.schedule":
      return <ScheduleSettings />;
    case "trigger.git":
      return <GitSettings />;
    case "trigger.manual":
      return <ManualSettings />;
    default:
      return null;
  }
}

/** Focus the form field a problem names (the closest anchor that covers it). */
function focusField(root: HTMLElement | null, field: string | undefined): void {
  if (!root || !field) return;
  const anchors = [...root.querySelectorAll<HTMLElement>("[data-wf-field]")];
  const best = anchors
    .filter((anchor) => {
      const name = anchor.dataset.wfField ?? "";
      return field === name || field.startsWith(`${name}.`);
    })
    .sort((a, b) => (b.dataset.wfField?.length ?? 0) - (a.dataset.wfField?.length ?? 0))[0];
  if (!best) return;
  best.scrollIntoView({ block: "center", behavior: "smooth" });
  // The control itself, not the (i) or copy button in its label row: a form control first, then an
  // editing button (a switch, a choice, "Clear it"), then anything.
  const focusable =
    best.querySelector<HTMLElement>('input:not([type="hidden"]), select, textarea, [contenteditable="true"]') ??
    best.querySelector<HTMLElement>("button:not([data-view-button])") ??
    best.querySelector<HTMLElement>('button, [role="button"]');
  focusable?.focus({ preventScroll: true });
}

/**
 * Problems as tinted rows; a row is a button that calls `onPick` unless
 * `pickable` says there is nowhere to go for it. `strip` drops the leading
 * "BlockName: " (inside a block's inspector the name is on screen).
 */
export const ProblemList: React.FC<{
  problems: readonly WorkflowProblem[];
  onPick: (problem: WorkflowProblem) => void;
  strip?: boolean;
  pickable?: (problem: WorkflowProblem) => boolean;
}> = ({ problems, onPick, strip = true, pickable }) => (
  <ul className="space-y-1">
    {problems.map((problem, index) => {
      const Icon = SEVERITY_ICON[problem.severity];
      const canPick = pickable?.(problem) ?? true;
      const className = cn(
        "flex w-full items-start gap-2 rounded-md px-2.5 py-1.5 text-left text-xs leading-[18px] transition-colors [.wf-touch_&]:min-h-10 [.wf-touch_&]:py-2.5",
        problem.severity === "error" && "bg-danger-soft/25 text-danger",
        problem.severity === "warning" && "bg-warn-soft/20 text-warn",
        problem.severity === "info" && "bg-neutral-900 text-neutral-400",
        canPick && problem.severity === "error" && "hover:bg-danger-soft/40",
        canPick && problem.severity === "warning" && "hover:bg-warn-soft/35",
        canPick && problem.severity === "info" && "hover:bg-neutral-800",
        canPick && FOCUS_RING
      );
      const content = (
        <>
          <Icon size={13} aria-hidden className="mt-[3px] shrink-0" />
          <span className="min-w-0 break-words">{strip ? problemText(problem) : problem.message}</span>
        </>
      );
      return (
        <li key={`${problem.code}:${problem.field ?? ""}:${index}`}>
          {canPick ? (
            <button type="button" onClick={() => onPick(problem)} className={className}>
              {content}
            </button>
          ) : (
            <div className={className}>{content}</div>
          )}
        </li>
      );
    })}
  </ul>
);

const plural = (count: number, word: string): string => `${count} ${word}${count === 1 ? "" : "s"}`;

/**
 * A block's problems in one line ("2 errors · 1 warning") that opens into the
 * list; a single problem shows as its own row straight away.
 */
const ProblemBar: React.FC<{
  problems: readonly WorkflowProblem[];
  onPick: (problem: WorkflowProblem) => void;
  pickable?: (problem: WorkflowProblem) => boolean;
  className?: string;
}> = ({ problems, onPick, pickable, className }) => {
  const [open, setOpen] = useState(false);
  const listId = useId();
  if (problems.length === 0) return null;
  if (problems.length === 1) {
    return (
      <div className={className}>
        <ProblemList problems={problems} onPick={onPick} pickable={pickable} />
      </div>
    );
  }
  const errors = problems.filter((problem) => problem.severity === "error").length;
  const warnings = problems.filter((problem) => problem.severity === "warning").length;
  const others = problems.length - errors - warnings;
  const words = [
    errors > 0 ? plural(errors, "error") : null,
    warnings > 0 ? plural(warnings, "warning") : null,
    others > 0 ? plural(others, "note") : null
  ].filter((part): part is string => part !== null);
  const Icon = errors > 0 ? AlertCircle : AlertTriangle;
  return (
    <div className={className}>
      <button
        type="button"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        onClick={() => setOpen(!open)}
        className={cn(
          "flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs leading-[18px] transition-colors [.wf-touch_&]:min-h-10",
          errors > 0 ? "bg-danger-soft/25 text-danger hover:bg-danger-soft/40" : "bg-warn-soft/20 text-warn hover:bg-warn-soft/35",
          FOCUS_RING
        )}
      >
        <Icon size={13} aria-hidden className="shrink-0" />
        <span className="min-w-0 flex-1 font-medium">{words.join(" · ")}</span>
        <ChevronDown
          size={13}
          aria-hidden
          className={cn("shrink-0 text-neutral-400 transition-transform duration-200 ease-out-expo motion-reduce:transition-none", open && "rotate-180")}
        />
      </button>
      {open ? (
        <div id={listId} className="mt-1 max-h-[40dvh] animate-menu-in overflow-y-auto overscroll-contain motion-reduce:animate-none">
          <ProblemList problems={problems} onPick={onPick} pickable={pickable} />
        </div>
      ) : null}
    </div>
  );
};

/** A problem about the block's pinned output (it lives on the Data tab). */
const isPinnedProblem = (problem: WorkflowProblem): boolean => problem.field?.startsWith("pinned.") ?? false;

function severityCounts(problems: readonly WorkflowProblem[]): ProblemCounts {
  return {
    errors: problems.filter((problem) => problem.severity === "error").length,
    warnings: problems.filter((problem) => problem.severity === "warning").length
  };
}

/** A disabled block says so under its name, on both tabs, with the way back. */
const DisabledNotice: React.FC<{ readOnly: boolean }> = ({ readOnly }) => {
  const { node } = useInspector();
  const setNode = useNodeSetter();
  if (node.disabled !== true || node.type === "note") return null;
  return (
    <div className="mt-2.5 flex items-center gap-2 rounded-md bg-warn-soft/20 py-1 pl-2.5 pr-1 text-xs text-neutral-300">
      <Power size={13} aria-hidden className="shrink-0 text-warn" />
      <p className="min-w-0 flex-1 py-0.5">
        <span className="font-medium text-warn">Disabled.</span>{" "}
        {isTriggerType(node.type) ? "It won't start the workflow." : "Runs skip it and pass its input on."}
      </p>
      {readOnly ? null : (
        <SmallButton variant="ghost" className="h-6 text-neutral-100" onClick={() => setNode({ disabled: undefined }, "disabled")}>
          Enable
        </SmallButton>
      )}
    </div>
  );
};

const NameField: React.FC<{ editor: WorkflowEditor; node: WorkflowNode; workflow: Workflow; readOnly: boolean }> = ({
  editor,
  node,
  workflow,
  readOnly
}) => {
  const [text, setText] = useState(node.name);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  useEffect(() => {
    setText(node.name);
    setError(null);
  }, [node.id, node.name]);

  const validate = (value: string): string | null => {
    if (!WORKFLOW_NODE_NAME_PATTERN.test(value)) return "Letters, digits and _; starts with a letter; at most 40.";
    if (workflow.nodes.some((other) => other.id !== node.id && other.name === value)) return "Another block has this name.";
    return null;
  };

  const commit = (): void => {
    const value = text.trim();
    if (value === node.name) return;
    const problem = validate(value);
    if (problem) {
      setError(problem);
      return;
    }
    const refusal = editor.applyOps([{ op: "rename_node", node: node.id, to: value }]);
    setError(refusal);
  };

  return (
    <div className="min-w-0 flex-1" data-wf-field="name">
      <input
        value={text}
        readOnly={readOnly}
        title={text}
        aria-label="Block name"
        aria-invalid={error !== null}
        spellCheck={false}
        onChange={(event) => {
          setText(event.target.value);
          setError(event.target.value.trim() === node.name ? null : validate(event.target.value.trim()));
        }}
        onFocus={() => setEditing(!readOnly)}
        onBlur={() => {
          setEditing(false);
          commit();
        }}
        onKeyDown={(event) => {
          if (isComposingKey(event)) return;
          if (event.key === "Enter") {
            event.preventDefault();
            // Leaving the field commits.
            (event.target as HTMLInputElement).blur();
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            setText(node.name);
            setError(null);
            // Leaving the field commits its text: only once the old name is drawn.
            requestAnimationFrame(() => (event.target as HTMLInputElement).blur());
          }
        }}
        className={cn(
          "h-7 w-full min-w-0 text-ellipsis rounded-md border bg-transparent px-1.5 text-read font-semibold text-neutral-50 transition-[border-color,background-color,box-shadow] duration-150",
          "focus:outline-none",
          !readOnly && "can-hover:hover:border-neutral-700/80 focus:border-accent focus:bg-neutral-900/60 focus:ring-[3px] focus:ring-accent-solid/25",
          error ? "border-danger/60" : "border-transparent"
        )}
      />
      {error ? (
        <p role="alert" className="mt-1 px-1.5 text-xs text-danger">
          {error}
        </p>
      ) : editing && node.type !== "note" && node.type !== "stop" ? (
        <p className="mt-1 animate-fade-in px-1.5 text-xs text-neutral-400 motion-reduce:animate-none">
          Renaming updates every <code className="font-mono text-neutral-400 [overflow-wrap:anywhere]">nodes.{node.name}</code> in the workflow.
        </p>
      ) : null}
    </div>
  );
};

export const Inspector: React.FC<InspectorProps> = ({
  editor,
  workflow,
  selectedIds,
  problems,
  readOnly,
  projectPath,
  secretNames,
  onOpenSecrets,
  onOpenRun,
  onClose,
  onDeleteSelection,
  onDuplicateSelection,
  onToggleDisabled,
  onSelectNode,
  summaryContext
}) => {
  const phone = usePhoneLayout();
  // A touch screen wide enough for the desktop column (a tablet in landscape) still gets the
  // finger-sized form the phone sheet has (`wf-touch`: 40 px fields, 16 px text, bigger buttons).
  const coarse = useMediaQuery("(pointer: coarse)");
  const touch = coarse && !phone ? "wf-touch" : undefined;
  const [tab, setTab] = useState<"settings" | "data">("settings");
  // The whole inspector: the name (header) is a problem's target as well as the Settings body.
  const rootRef = useRef<HTMLDivElement | null>(null);
  // Picking a problem: Settings shows, the sections holding the field open (they read `reveal` while
  // rendering), and the field is focused once that has committed.
  const [reveal, setReveal] = useState<InspectorReveal | null>(null);
  const revealNonce = useRef(0);
  const revealField = useCallback((field: string) => {
    const nonce = ++revealNonce.current;
    setTab("settings");
    setReveal({ field, nonce });
    requestAnimationFrame(() => {
      focusField(rootRef.current, field);
      setReveal((current) => (current?.nonce === nonce ? null : current));
    });
  }, []);
  const node = selectedIds.length === 1 ? workflow.nodes.find((candidate) => candidate.id === selectedIds[0]) : undefined;
  const nodeProblems = useMemo(
    () =>
      node
        ? problems
            .filter((problem) => problem.nodeId === node.id)
            .sort((a, b) => ["error", "warning", "info"].indexOf(a.severity) - ["error", "warning", "info"].indexOf(b.severity))
        : [],
    [problems, node]
  );

  const context = useMemo<InspectorContextValue | null>(() => {
    if (!node) return null;
    return {
      editor,
      workflow,
      node,
      readOnly,
      projectPath,
      secretNames,
      scope: completionScopeFor(workflow, node.id, { secretNames }),
      promptScope: completionScopeFor(workflow, node.id, { secretNames, promptVariables: true }),
      problems: nodeProblems,
      openSecrets: onOpenSecrets,
      reveal,
      revealField
    };
  }, [editor, workflow, node, readOnly, projectPath, secretNames, nodeProblems, onOpenSecrets, reveal, revealField]);

  /** A picked problem: a pinned-output one opens the Data tab; any other opens and focuses its field. */
  const pickProblem = useCallback(
    (problem: WorkflowProblem) => {
      if (isPinnedProblem(problem)) setTab("data");
      else if (problem.field) revealField(problem.field);
    },
    [revealField]
  );

  if (selectedIds.length > 1) {
    const chosen = workflow.nodes.filter((candidate) => selectedIds.includes(candidate.id));
    const someOn = chosen.some((candidate) => !candidate.disabled);
    const someOff = chosen.some((candidate) => candidate.disabled);
    return (
      <div className={cn("flex h-full min-h-0 flex-col", touch)}>
        <div className="flex h-12 shrink-0 items-center justify-between gap-2 border-b border-neutral-800/70 pl-4 pr-2">
          <h2 className="min-w-0 truncate text-read font-semibold text-neutral-50">{selectedIds.length} blocks selected</h2>
          <IconButton label="Clear the selection" onClick={onClose}>
            <X size={15} />
          </IconButton>
        </div>
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain p-4">
          {!readOnly ? (
            <div className="space-y-2">
              <div className="flex flex-wrap gap-2">
                <SmallButton icon={<Copy size={12} />} onClick={onDuplicateSelection}>
                  Duplicate
                </SmallButton>
                <SmallButton
                  icon={<Power size={12} />}
                  onClick={onToggleDisabled}
                  title={someOn && someOff ? "Some are already disabled: this disables every selected block" : undefined}
                >
                  {someOn ? (someOff ? "Disable all" : "Disable") : "Enable"}
                </SmallButton>
                <SmallButton icon={<Trash2 size={12} />} onClick={onDeleteSelection} className="hover:border-danger/50 hover:text-danger">
                  Delete
                </SmallButton>
              </div>
            </div>
          ) : (
            <Hint>Pick one to see its settings.</Hint>
          )}
          <ul aria-label="Selected blocks" className="-mx-2 space-y-0.5">
            {chosen.map((candidate) => (
              <li key={candidate.id}>
                <button
                  type="button"
                  onClick={() => onSelectNode(candidate.id)}
                  className={cn(
                    "flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors can-hover:hover:bg-neutral-800/50 active:bg-neutral-800/70 [.wf-touch_&]:min-h-12",
                    FOCUS_RING
                  )}
                >
                  <BlockTile type={candidate.type} agent={blockAgent(candidate)} size="sm" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-ui font-medium text-neutral-100" title={candidate.name}>
                      {candidate.name}
                    </span>
                    <span className="block truncate text-xs text-neutral-400">{blockTitle(candidate.type)}</span>
                  </span>
                  {candidate.disabled ? <Badge tone="warn">Disabled</Badge> : null}
                </button>
              </li>
            ))}
          </ul>
        </div>
      </div>
    );
  }

  if (!node || !context) {
    const general = problems.filter((problem) => !problem.nodeId || problem.severity === "info");
    return (
      <div className={cn("flex h-full min-h-0 flex-col", touch)}>
        <div className="min-h-0 flex-1 space-y-6 overflow-y-auto overscroll-contain p-4">
          <div className="space-y-1">
            <h2 className="text-read font-semibold text-neutral-50">Select a block to see its settings</h2>
            <p className="text-xs text-pretty text-neutral-400">
              Add one with the “+” after a block, from the palette, or by pressing Tab over the canvas.
            </p>
          </div>
          {general.length > 0 ? (
            <div className="space-y-2">
              <GroupLabel>This workflow</GroupLabel>
              <ProblemList
                problems={general}
                onPick={(problem) => problem.nodeId && onSelectNode(problem.nodeId)}
                pickable={(problem) => problem.nodeId !== undefined}
                strip={false}
              />
            </div>
          ) : null}
          {/* Keyboard shortcuts mean nothing without a keyboard and a pointer that hovers. */}
          <div className="space-y-2 [.wf-touch_&]:hidden">
            <GroupLabel>Shortcuts</GroupLabel>
            <dl className="space-y-1.5 text-xs text-neutral-400">
              {[
                [["Tab"], "Add a block at the pointer"],
                [["⌘/Ctrl", "C"], "Copy (V pastes, D duplicates)"],
                [["⌘/Ctrl", "Z"], "Undo (⇧ redoes)"],
                [["Arrows"], "Nudge (⇧ by 10)"],
                [["Delete"], "Remove the selection"],
                [["⇧", "Drag"], "Select an area"]
              ].map(([keys, text]) => (
                <div key={text as string} className="flex items-center justify-between gap-3">
                  <dd>{text}</dd>
                  <dt className="flex shrink-0 gap-1">
                    {(keys as string[]).map((key) => (
                      <Kbd key={key}>{key}</Kbd>
                    ))}
                  </dt>
                </div>
              ))}
            </dl>
          </div>
        </div>
      </div>
    );
  }

  const entry = WORKFLOW_BLOCK_CATALOG[node.type];
  const listed = nodeProblems.filter((problem) => problem.severity !== "info");
  const settingsCounts = severityCounts(listed.filter((problem) => !isPinnedProblem(problem)));
  const dataCounts = severityCounts(listed.filter(isPinnedProblem));
  const hasPin = workflow.pinned !== undefined && node.id in workflow.pinned;
  const summary = node.type === "note" ? "" : nodeSummary(node, summaryContext ?? {});
  // The kind of block, unless its name or its summary already begins with it ("Wait": "Wait 5 min").
  const kind = entry.title.toLowerCase();
  const kindSaid =
    summary !== "" && (node.name.toLowerCase().replace(/[ _]\d+$/, "") === kind || summary.toLowerCase().startsWith(`${kind} `));
  const referable = node.type !== "note" && node.type !== "stop";
  return (
    <InspectorContext.Provider value={context}>
      {/* Under ~700 px of height (a small or landscape phone, a short window) the header scrolls away with the
          form instead of keeping half the screen. */}
      <div
        ref={rootRef}
        className={cn(
          "flex h-full min-h-0 flex-col [@media(max-height:700px)]:overflow-y-auto [@media(max-height:700px)]:overscroll-contain",
          touch
        )}
      >
        <div className="shrink-0 border-b border-neutral-800/70 px-4 pb-3 pt-3 short:pb-2 short:pt-2">
          <div className="flex items-start gap-1.5">
            <span className="mr-1 mt-0.5">
              <BlockTile type={node.type} agent={blockAgent(node)} />
            </span>
            <div className="min-w-0 flex-1">
              <NameField key={node.id} editor={editor} node={node} workflow={workflow} readOnly={readOnly} />
              <p className="line-clamp-2 px-1.5 text-xs text-neutral-400 [overflow-wrap:anywhere]" title={summary || undefined}>
                {kindSaid ? null : <span className="text-neutral-300">{entry.title}</span>}
                {summary && !kindSaid ? " · " : null}
                {summary}
              </p>
            </div>
            <span className="-mr-2 flex shrink-0 items-center gap-1">
              <HelpTip label={`the ${entry.title} block`} align="end">
                <BlockGuide type={node.type} />
                {referable ? (
                  <div className="space-y-1">
                    <p>Blocks after it read its output as</p>
                    <CopyChip text={outputReference(node.name)} />
                  </div>
                ) : null}
              </HelpTip>
              <IconButton label="Close the inspector" onClick={onClose}>
                <X size={15} />
              </IconButton>
            </span>
          </div>
          <DisabledNotice readOnly={readOnly} />
          {node.type !== "note" ? (
            <Segmented
              label="Inspector tab"
              size={phone ? "md" : "sm"}
              value={tab}
              onChange={setTab}
              className="mt-3"
              options={[
                {
                  id: "settings",
                  label: (
                    <>
                      Settings
                      <ProblemBadge problems={settingsCounts} />
                    </>
                  )
                },
                {
                  id: "data",
                  label: (
                    <>
                      Data
                      {hasPin ? (
                        <span className="inline-flex text-info" title="It has a pinned output">
                          <Pin size={11} aria-label="Pinned output" />
                        </span>
                      ) : null}
                      <ProblemBadge problems={dataCounts} />
                    </>
                  )
                }
              ]}
            />
          ) : null}
          <ProblemBar problems={listed} onPick={pickProblem} pickable={(problem) => problem.field !== undefined} className="mt-2.5" />
        </div>
        {/* Keyed by the block: pin editor text, field drafts and CodeMirror undo stacks never carry over to another block. */}
        <div
          className="min-h-0 flex-1 overflow-y-auto overscroll-contain [@media(max-height:700px)]:flex-none [@media(max-height:700px)]:overflow-visible"
          data-inspector-body=""
        >
          {tab === "settings" || node.type === "note" ? (
            <ReadOnlyFieldset key={node.id} readOnly={readOnly} className="min-w-0">
              <SettingsFor type={node.type} />
              {node.type !== "note" ? <CommonSettings /> : null}
            </ReadOnlyFieldset>
          ) : (
            <DataTab key={node.id} onOpenRun={onOpenRun} />
          )}
        </div>
      </div>
    </InspectorContext.Provider>
  );
};
