/**
 * The inspector's Data tab: what the block produced and
 * received in the workflow's latest run, with "Test block";
 * its pinned output (what a test of a later block gets instead
 * of running this one); and how later blocks read its output.
 */

import React, { useMemo, useState } from "react";
import { ArrowRight, Loader2, Pencil, Pin, PinOff, Play } from "lucide-react";

import {
  isTriggerType,
  WORKFLOW_BLOCK_CATALOG,
  WORKFLOW_EXPRESSION_ROOT_GUIDE,
  type WorkflowGuideItem,
  type WorkflowRunSummary
} from "@orquester/api";

import { useApi } from "../../../context/orquester-context";
import { cn } from "../../../lib/cn";
import { relativeTime } from "../../../lib/relative-time";
import { blockOutputGuide } from "../../../lib/workflows/guide-text";
import { useWorkflowRun, useWorkflowRuns } from "../../../lib/workflows/hooks";
import {
  blockInputOf,
  canPin,
  outputReference,
  parsePinnedText,
  pinDraftText,
  pinnableOutputOf,
  pinnableValue,
  testStartedNote
} from "../../../lib/workflows/inspector-data";
import { blockElapsedMs, blockStatusView, formatStepDuration, runStatusView, type StatusView } from "../../../lib/workflows/run-view";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { CodeText } from "../../ui/code-text";
import { ConfirmDialog } from "../../ui/confirm-dialog";
import { SkeletonRows } from "../../ui/skeleton";
import { usePhoneLayout } from "../phone/phone-context";
import { JsonTree } from "../runs/JsonTree";
import { StatusGlyph, statusText, useNow } from "../runs/shared";
import { Callout, CopyChip, Disclosure, SmallButton, TextArea } from "../ui/controls";
import { GuideItems, GuideSections } from "../ui/GuideText";
import { GateRunSection } from "../gates/GateDecision";
import { ASIDE_BUTTON, FormSection, GroupLabel, Hint, Messages } from "./form";
import { fieldMessages, useInspector } from "./inspector-context";

const MUTED = "text-xs text-pretty text-neutral-400";

/** "an If", "a Switch" (`capital`: "An If"). */
function withArticle(title: string, capital = false): string {
  const article = /^[aeiou]/i.test(title) ? "an" : "a";
  return `${capital ? article[0]!.toUpperCase() + article.slice(1) : article} ${title}`;
}

/** The shared guide's `nodes.<Name>.…` paths, with this block's name in them. */
function nodePathGuide(name: string): WorkflowGuideItem[] {
  return WORKFLOW_EXPRESSION_ROOT_GUIDE.filter((row) => row.root === "nodes").map((row) => ({
    term: row.path.replace("<Name>", () => name),
    text: row.text
  }));
}

/** How later blocks read this block's output, and what it holds. */
const UseItsData: React.FC = () => {
  const { node } = useInspector();
  const entry = WORKFLOW_BLOCK_CATALOG[node.type];
  const reference = outputReference(node.name);
  const outputGuide = blockOutputGuide(node.type);
  if (node.type === "stop") {
    return (
      <FormSection title="Read it from other blocks">
        <p className={MUTED}>
          <CodeText text={entry.output} /> Nothing runs after it.
        </p>
      </FormSection>
    );
  }
  return (
    <FormSection
      title="Read it from other blocks"
      help={
        <>
          <p>
            Type <code className="font-mono">{"{{"}</code> in a field that takes data (a prompt, a URL, a variable, a condition) to insert
            it. Only blocks that finished before the one reading them are there.
          </p>
          <p>
            Add a path for one field: <code className="font-mono">{`{{ nodes.${node.name}.output.text }}`}</code>.
          </p>
          <GuideItems items={nodePathGuide(node.name)} />
          <p>Renaming the block updates every reference to it.</p>
        </>
      }
    >
      {isTriggerType(node.type) ? (
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] items-center gap-x-4 gap-y-2 text-xs text-neutral-400">
          <dt>Whichever trigger fired</dt>
          <dd>
            <CopyChip text="{{ trigger }}" />
          </dd>
          <dt>Only this one</dt>
          <dd>
            <CopyChip text={reference} />
          </dd>
        </dl>
      ) : (
        <CopyChip text={reference} />
      )}
      <div className="space-y-1">
        <GroupLabel help={outputGuide.length > 0 ? <GuideSections sections={outputGuide} /> : undefined} helpLabel="what it holds">
          What it holds
        </GroupLabel>
        <p className="break-words text-xs text-neutral-300">
          <CodeText text={entry.output} />
        </p>
      </div>
    </FormSection>
  );
};

/** How the block (or the run) went, as the run views say it. */
const State: React.FC<{ view: StatusView; asks: boolean }> = ({ view, asks }) => (
  <span className="inline-flex items-center gap-1.5">
    <StatusGlyph icon={view.icon} size={14} asks={asks} />
    <span className={cn("font-medium", asks ? "text-warn" : statusText(view))}>{view.label}</span>
  </span>
);

export const DataTab: React.FC<{ onOpenRun?: (runId: string) => void }> = ({ onOpenRun }) => {
  const api = useApi();
  const { editor, workflow, node, readOnly, problems } = useInspector();
  const runs = useWorkflowRuns(workflow.id);
  const latest: WorkflowRunSummary | undefined = runs.runs[0];
  const run = useWorkflowRun(latest?.id ?? null);
  const block = run?.blocks[node.id];
  const live = block?.status === "running" || block?.status === "waiting";
  const now = useNow(live);
  const pinned = workflow.pinned?.[node.id];
  const hasPin = workflow.pinned !== undefined && node.id in workflow.pinned;
  const pinnable = canPin(node);
  const [editing, setEditing] = useState<string | null>(null);
  const [pinError, setPinError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [testNote, setTestNote] = useState<string | null>(null);
  const [confirmAgent, setConfirmAgent] = useState(false);
  const [pinning, setPinning] = useState(false);

  const input = useMemo(
    () => (run ? blockInputOf(run.blocks, run.detail?.definition ?? workflow, node.id, run.takenEdges) : { kind: "none" as const }),
    [run, workflow, node.id]
  );

  const pin = (value: unknown | null): void => {
    const refusal = editor.applyOps([{ op: "set_pinned", node: node.id, output: value }]);
    setPinError(refusal);
    if (refusal === null) setEditing(null);
  };

  /** "Pin this output": the whole output, read from the daemon when the run kept only a preview. */
  const pinFromRun = async (): Promise<void> => {
    if (!block || !latest) return;
    setPinning(true);
    setPinError(null);
    try {
      const whole = await pinnableOutputOf(block, () => api.getWorkflowNodeOutput(latest.id, node.id));
      // Pinning null would remove the pin instead.
      if (!pinnableValue(whole)) setPinError("Its whole output is null: there is nothing to pin.");
      else pin(whole);
    } catch (error) {
      setPinError(error instanceof Error && error.message ? `Couldn't read the whole output: ${error.message}` : "Couldn't read the whole output.");
    } finally {
      setPinning(false);
    }
  };

  const test = async (): Promise<void> => {
    setTesting(true);
    setTestNote(null);
    try {
      // The daemon tests the version it holds, so nothing runs while that is not the one on screen.
      const unsaved = await editor.savePending();
      if (unsaved) {
        setTestNote(unsaved);
        return;
      }
      const answer = await api.testWorkflowNode(workflow.id, node.id, { usePinned: true });
      setTestNote(testStartedNote(answer));
      if (answer.runId) onOpenRun?.(answer.runId);
    } catch (error) {
      setTestNote(error instanceof Error ? error.message : "Couldn't start the test.");
    } finally {
      setTesting(false);
    }
  };

  const trigger = isTriggerType(node.type);
  const variant = usePhoneLayout() ? "sheet" : "docked";
  const outputPath = `nodes.${node.name}.output`;
  const pinnedMessages = fieldMessages(problems, `pinned.${node.id}`);
  // Parsed once per edit, not per render (the text can be up to 1 MiB).
  const draft = useMemo(() => (editing === null ? null : parsePinnedText(editing, node)), [editing, node]);

  const pinnedSection =
    !trigger && (pinnable || hasPin || node.type === "if" || node.type === "switch") ? (
      <FormSection title="Pinned output" help="When you test a block after this one, it gets the pinned output instead of running this block. Normal runs ignore it.">
        {editing !== null ? (
          <div className="space-y-2">
            <TextArea
              value={editing}
              onValue={(text) => {
                setEditing(text);
                setPinError(null);
              }}
              mono
              rows={8}
              autosize
              maxRows={20}
              invalid={draft !== null && !draft.ok}
              aria-label="Pinned output as JSON"
            />
            {draft !== null && !draft.ok ? null : <Hint>A test of a later block gets exactly this.</Hint>}
            <Messages error={draft !== null && !draft.ok ? draft.error : null} />
            <Messages error={pinError} />
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                size="sm"
                disabled={draft === null || !draft.ok}
                onClick={() => {
                  if (draft?.ok) pin(draft.value);
                }}
              >
                Pin it
              </Button>
              <SmallButton variant="ghost" onClick={() => setEditing(null)}>
                Cancel
              </SmallButton>
            </div>
          </div>
        ) : hasPin ? (
          <div className="space-y-3">
            {pinnable ? null : (
              <Callout tone="warn" title="Pinned, but never used">
                {node.type === "stop"
                  ? "Nothing runs after a Stop block, so a pinned output is never read."
                  : `Tests take ${withArticle(WORKFLOW_BLOCK_CATALOG[node.type].title)} block's result from a recent run instead of a pinned output.`}
              </Callout>
            )}
            <Messages {...pinnedMessages} />
            <Messages error={pinError} />
            <JsonTree value={pinned} rootLabel="output" rootPath={outputPath} variant={variant} />
            {!readOnly ? (
              <div className="flex flex-wrap gap-2">
                {pinnable ? (
                  <SmallButton icon={<Pencil size={12} />} onClick={() => setEditing(JSON.stringify(pinned, null, 2) ?? "{}")}>
                    Edit
                  </SmallButton>
                ) : null}
                <SmallButton icon={<PinOff size={12} />} onClick={() => pin(null)}>
                  Unpin
                </SmallButton>
              </div>
            ) : null}
          </div>
        ) : pinnable ? (
          <div className="space-y-2">
            <p className={MUTED}>
              Pin an output to test the blocks after this one without running it again.
            </p>
            {!readOnly ? (
              <SmallButton icon={<Pencil size={12} />} onClick={() => setEditing(pinDraftText(block))}>
                Write sample output
              </SmallButton>
            ) : null}
          </div>
        ) : (
          <p className={MUTED}>
            {withArticle(WORKFLOW_BLOCK_CATALOG[node.type].title, true)} block picks a branch, so it can't be pinned: tests of
            later blocks take its result from a recent run.
          </p>
        )}
      </FormSection>
    ) : null;

  const runView = latest ? runStatusView(latest) : null;
  const blockView = block ? blockStatusView(block.status) : null;

  const testHelp = trigger ? (
    <p>
      Runs only this trigger and opens the test run. It outputs what a manual start would,{" "}
      <code className="font-mono">{'{ kind: "manual", input: null }'}</code>, not a real event.
    </p>
  ) : (
    <>
      <p>
        Runs only this block, for real, and opens the test run. Its input is the pinned output of the blocks before it, or else their
        results from a recent run.
      </p>
      {hasPin ? <p>Its own pinned output isn't used: the point is to run it.</p> : null}
      {node.disabled ? <p>It's disabled, so the test only passes its input through.</p> : null}
    </>
  );

  return (
    <>
      <FormSection
        title="Latest run"
        help={readOnly ? undefined : testHelp}
        aside={
          readOnly ? undefined : (
            <SmallButton
              icon={testing ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : <Play size={12} aria-hidden />}
              disabled={testing}
              title={trigger ? undefined : "Runs only this block, for real"}
              onClick={() => (node.type === "agent" && !node.disabled ? setConfirmAgent(true) : void test())}
            >
              Test block
            </SmallButton>
          )
        }
      >
        {testNote ? <Hint className="text-xs text-neutral-300">{testNote}</Hint> : null}
        {!latest || !runView ? (
          <p className={MUTED}>
            No run yet. {readOnly ? "What it receives and returns shows here once the workflow has run." : "Run the workflow, or test this block, to see what it receives and returns."}
          </p>
        ) : (
          <>
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-neutral-400">
              <State view={blockView ?? runView} asks={block?.status === "waiting" && (node.type === "gate" || block.gateId !== undefined)} />
              {block && block.attempt > 1 ? <span>after {block.attempt} tries</span> : null}
              <span className="tabular-nums">
                {live ? `for ${formatStepDuration(blockElapsedMs(block, now))}` : relativeTime(latest.startedAt ?? latest.queuedAt, now)}
              </span>
              {latest.test ? <Badge>Test run</Badge> : null}
              {block?.pinned ? <Badge>Pinned output</Badge> : null}
              {onOpenRun ? (
                <SmallButton variant="ghost" onClick={() => onOpenRun(latest.id)} className={cn(ASIDE_BUTTON, "ml-auto text-xs")}>
                  Open run
                  <ArrowRight size={12} aria-hidden />
                </SmallButton>
              ) : null}
            </div>

            {!block ? (
              run?.detail ? (
                <p className={MUTED}>The latest run didn't reach this block.</p>
              ) : run?.error ? (
                <Messages error={`Couldn't load that run: ${run.error}`} />
              ) : (
                <SkeletonRows rows={2} icon={false} label="Loading the latest run" />
              )
            ) : (
              <>
                {/* A test run's gate is answered here and in the run view. */}
                <GateRunSection
                  runId={latest.id}
                  nodeId={node.id}
                  definition={run?.detail?.definition ?? null}
                  loopLimits={run?.loopLimits}
                  now={now}
                  variant={variant}
                />

                {block.error ? <Callout tone="danger">{block.error.message}</Callout> : null}
                {block.output !== undefined ? (
                  <div className="space-y-2">
                    <GroupLabel
                      aside={
                        !readOnly && pinnable && pinnableValue(block.output) ? (
                          <SmallButton
                            variant="ghost"
                            icon={pinning ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : <Pin size={12} aria-hidden />}
                            onClick={() => void pinFromRun()}
                            disabled={pinning}
                            title={block.outputTruncated ? "Pins the whole output, read from the run" : "Tests of later blocks get this output"}
                            className={ASIDE_BUTTON}
                          >
                            {hasPin ? "Pin this instead" : "Pin this output"}
                          </SmallButton>
                        ) : undefined
                      }
                    >
                      Output
                    </GroupLabel>
                    <JsonTree value={block.output} rootLabel="output" rootPath={outputPath} variant={variant} />
                    {block.outputTruncated ? <Hint>Only a preview is shown here; the run view loads the whole output.</Hint> : null}
                    {pinError && editing === null && !hasPin ? <Messages error={pinError} /> : null}
                  </div>
                ) : !block.error ? (
                  <p className={MUTED}>{block.status === "running" || block.status === "waiting" ? "Its output shows here when it finishes." : "No output."}</p>
                ) : null}

                {trigger ? null : input.kind === "none" ? (
                  <Hint>It received no input in that run.</Hint>
                ) : (
                  <Disclosure label="Input" summary={input.kind === "single" ? `from ${input.from}` : `from ${Object.keys(input.value).length} blocks`}>
                    <div className="space-y-2">
                      <Hint>{input.kind === "single" ? `From ${input.from}.` : "Several blocks arrived: their outputs, by block name."}</Hint>
                      <JsonTree value={input.value} rootLabel="input" rootPath="input" variant={variant} />
                    </div>
                  </Disclosure>
                )}
              </>
            )}
          </>
        )}
        {/* Mounted only while asked (closing unmounts it, which hands focus back the same way). */}
        {confirmAgent ? (
          <ConfirmDialog
            open
            title="Start a real agent session?"
            message={`Testing runs the agent for real: it opens a chat, works in the project and uses your quota.${
              hasPin ? " (Its pinned output is only used when you test the blocks after it.)" : ""
              }`}
            confirmLabel="Run the agent"
            onCancel={() => setConfirmAgent(false)}
            onConfirm={() => {
              setConfirmAgent(false);
              void test();
            }}
          />
        ) : null}
      </FormSection>

      {pinnedSection}

      <UseItsData />
    </>
  );
};
