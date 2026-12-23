/**
 * The flow blocks' forms (workflows spec §4): If and Switch as a no-code rule
 * builder, and the small forms of Merge, Stop, Wait, Run workflow and the
 * sticky note. Each says in words what the block does with its choices, and
 * every field validation can point at is anchored, so picking a problem opens
 * and focuses it.
 */

import React, { useMemo, useRef, useState } from "react";
import { ExternalLink, Plus, X } from "lucide-react";

import {
  isValidTimeZone,
  UNSET_SUBWORKFLOW_ID,
  WORKFLOW_RULE_GUIDE,
  WORKFLOW_RULE_OPERATOR_GUIDE,
  type RuleOperator,
  type WorkflowRule
} from "@orquester/api";
import { NOTE_COLORS } from "@orquester/config";

import { cn } from "../../../lib/cn";
import { isUnaryOperator, RULE_OPERATOR_LABELS } from "../../../lib/workflows/catalog-ui";
import { blockGuideSection, guideItemText } from "../../../lib/workflows/guide-text";
import {
  caseLabelNote,
  caseOutputName,
  incomingBlockNames,
  mergeOutputExample,
  rulesSummary,
  timeZoneLabel,
  waitConfigForKind,
  type WaitConfig
} from "../../../lib/workflows/flow-settings";
import { useWorkflowsState } from "../../../lib/workflows/hooks";
import { useAppStore } from "../../../store/app";
import { updateNode } from "../canvas/ops";
import {
  CopyChip,
  DurationInput,
  Field,
  FOCUS_RING,
  IconButton,
  Segmented,
  SelectInput,
  SmallButton,
  TextArea,
  TextInput,
  TimeInput,
  ViewButton
} from "../ui/controls";
import { GuideItems, GuideText } from "../ui/GuideText";
import { timeZones } from "../WorkflowSettingsModal";
import { ASIDE_BUTTON, FormSection, GroupLabel, Hint, Item, ITEM_NAME_INPUT, ItemIndex, ItemList, Messages, useMoveFocus } from "./form";
import {
  ConfigField,
  fieldMessages,
  FieldAnchor,
  InspectorSection,
  problemsAt,
  useConfigSetter,
  useFieldMessages,
  useInspector,
  useRevealOpen,
  useSectionProblems
} from "./inspector-context";
import { TemplateEditor } from "./TemplateEditor";

type Combine = "all" | "any";

interface IfConfig {
  combine: Combine;
  rules: WorkflowRule[];
}
interface SwitchCase {
  label: string;
  combine: Combine;
  rules: WorkflowRule[];
}
interface SwitchConfig {
  cases: SwitchCase[];
  fallback: boolean;
}

const OPERATOR_GROUPS: { label: string; ops: RuleOperator[] }[] = [
  { label: "Text", ops: ["equals", "notEquals", "contains", "notContains", "startsWith", "endsWith", "matches"] },
  { label: "Number", ops: ["gt", "gte", "lt", "lte"] },
  { label: "Value", ops: ["isEmpty", "isNotEmpty", "exists", "isTrue", "isFalse"] }
];

/** The rule sides as the form names them (the shared guide calls them `left` / `right`). */
const RULE_SIDE_LABELS: Partial<Record<string, string>> = { left: "Value", right: "Compared with" };

/** A rule-guide or operator term as the form shows it: a side's label, an operator's label. */
function ruleTermLabel(term: string): React.ReactNode {
  const side = RULE_SIDE_LABELS[term];
  if (side !== undefined) return side;
  return term in RULE_OPERATOR_LABELS ? RULE_OPERATOR_LABELS[term as RuleOperator] : term;
}

/** How rules compare, for the Conditions / Cases help tip: the shared guide's rules, then each operator by group. */
const RulesGuide: React.FC = () => (
  <div className="space-y-2.5">
    <GuideItems items={WORKFLOW_RULE_GUIDE} termLabel={ruleTermLabel} />
    {OPERATOR_GROUPS.map((group) => (
      <section key={group.label} className="space-y-1">
        <h4 className="font-medium text-neutral-100">{group.label} checks</h4>
        <GuideItems items={group.ops.map((op) => ({ term: op, text: WORKFLOW_RULE_OPERATOR_GUIDE[op] }))} termLabel={ruleTermLabel} />
      </section>
    ))}
  </div>
);

/** Messages on a rule's `left` / `right`, and on the rule itself (anything else under it). */
function ruleMessages(problems: Parameters<typeof problemsAt>[0], field: string) {
  const left = fieldMessages(problems, `${field}.left`);
  const right = fieldMessages(problems, `${field}.right`);
  const rest = problemsAt(problems, field).filter(
    (problem) => !problem.field!.startsWith(`${field}.left`) && !problem.field!.startsWith(`${field}.right`)
  );
  return { left, right, rule: fieldMessages(rest, field) };
}

/**
 * One check, read left to right: the value, then how it is compared and with
 * what. The controls carry their names; the layout is the sentence.
 */
const RuleRow: React.FC<{
  rule: WorkflowRule;
  index: number;
  count: number;
  field: string;
  onChange: (rule: WorkflowRule) => void;
  onRemove: (() => void) | null;
}> = ({ rule, index, count, field, onChange, onRemove }) => {
  const { scope, problems, readOnly } = useInspector();
  const messages = ruleMessages(problems, field);
  const unary = isUnaryOperator(rule.op);
  const name = count > 1 ? `Rule ${index + 1}` : "Rule";
  const numeric = rule.op === "gt" || rule.op === "gte" || rule.op === "lt" || rule.op === "lte";
  return (
    <FieldAnchor field={field} className="space-y-1.5">
      <FieldAnchor field={`${field}.left`} className="flex min-w-0 items-start gap-1">
        <div className="min-w-0 flex-1 space-y-1">
          <TemplateEditor
            value={rule.left}
            onChange={(left) => onChange({ ...rule, left })}
            scope={scope}
            ariaLabel={`${name}: value`}
            placeholder="{{ input.status }}"
            invalid={messages.left.error !== null}
          />
          <Messages {...messages.left} />
        </div>
        {onRemove && !readOnly ? (
          <IconButton
            label={`Remove rule ${index + 1}`}
            tone="danger"
            onClick={onRemove}
          >
            <X size={14} aria-hidden />
          </IconButton>
        ) : null}
      </FieldAnchor>
      <div className={cn("flex items-start gap-1.5", onRemove && !readOnly && "pr-9 [.wf-touch_&]:pr-11")}>
        <SelectInput
          value={rule.op}
          aria-label={`${name}: comparison`}
          className={unary ? "min-w-0 flex-1" : "w-[42%] shrink-0"}
          onValue={(op) => {
            const next = op as RuleOperator;
            if (isUnaryOperator(next)) {
              const { right: _right, ...rest } = rule;
              onChange({ ...rest, op: next });
            } else onChange({ ...rule, op: next, right: rule.right ?? "" });
          }}
        >
          {OPERATOR_GROUPS.map((group) => (
            <optgroup key={group.label} label={group.label}>
              {group.ops.map((op) => (
                <option key={op} value={op}>
                  {RULE_OPERATOR_LABELS[op]}
                </option>
              ))}
            </optgroup>
          ))}
        </SelectInput>
        {!unary ? (
          <FieldAnchor field={`${field}.right`} className="min-w-0 flex-1 space-y-1">
            <TemplateEditor
              value={rule.right ?? ""}
              onChange={(right) => onChange({ ...rule, right })}
              scope={scope}
              ariaLabel={`${name}: compared with`}
              placeholder={rule.op === "matches" ? "^v\\d+" : numeric ? "0" : "value"}
              invalid={messages.right.error !== null}
            />
            <Messages {...messages.right} />
          </FieldAnchor>
        ) : null}
      </div>
      <Messages {...messages.rule} />
    </FieldAnchor>
  );
};

const RuleList: React.FC<{
  rules: WorkflowRule[];
  combine: Combine;
  fieldPrefix: string;
  /** Leads the all / any switch: "True when", "Matches when". */
  lead: string;
  onRules: (rules: WorkflowRule[]) => void;
  onCombine: (combine: Combine) => void;
}> = ({ rules, combine, fieldPrefix, lead, onRules, onCombine }) => (
  <div className="space-y-3">
    {rules.length > 1 ? (
      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-ui text-neutral-300">
        <span>{lead}</span>
        <Segmented
          label={`${lead}: all or any rule`}
          size="sm"
          value={combine}
          onChange={onCombine}
          options={[
            { id: "all", label: "All" },
            { id: "any", label: "Any" }
          ]}
          className="w-28 shrink-0"
        />
        <span>{combine === "all" ? "of these hold" : "of these holds"}</span>
      </div>
    ) : null}
    {rules.map((rule, index) => (
      <React.Fragment key={index}>
        {index > 0 ? (
          <div className="flex items-center gap-2 text-xs font-medium text-neutral-400">
            {combine === "all" ? "and" : "or"}
            <span aria-hidden className="h-px flex-1 bg-neutral-800/70" />
          </div>
        ) : null}
        <RuleRow
          rule={rule}
          index={index}
          count={rules.length}
          field={`${fieldPrefix}.${index}`}
          onChange={(next) => onRules(rules.map((current, i) => (i === index ? next : current)))}
          onRemove={rules.length > 1 ? () => onRules(rules.filter((_, i) => i !== index)) : null}
        />
      </React.Fragment>
    ))}
    <SmallButton variant="ghost" icon={<Plus size={13} />} onClick={() => onRules([...rules, { left: "", op: "equals", right: "" }])} className="-ml-1">
      Add a rule
    </SmallButton>
  </div>
);

export const IfSettings: React.FC = () => {
  const { node } = useInspector();
  const setConfig = useConfigSetter<IfConfig>();
  const config = node.config as IfConfig;
  const combine = useFieldMessages("config.combine");
  return (
    <InspectorSection
      title="Goes to True when"
      anchors={["config.rules", "config.combine"]}
      collapsible={false}
      help={<RulesGuide />}
    >
      {combine.error || combine.warning ? (
        <FieldAnchor field="config.combine">
          <Messages {...combine} />
        </FieldAnchor>
      ) : null}
      <FieldAnchor field="config.rules">
        <RuleList
          rules={config.rules}
          combine={config.combine}
          fieldPrefix="config.rules"
          lead="When"
          onRules={(rules) => setConfig({ rules }, "rules")}
          onCombine={(value) => {
            if (value !== config.combine) setConfig({ combine: value }, "combine");
          }}
        />
      </FieldAnchor>
    </InspectorSection>
  );
};

/** One Switch case: its number and label always shown, its rules folded away behind what they check. */
const CaseItem: React.FC<{
  entry: SwitchCase;
  index: number;
  labels: readonly string[];
  isNew: boolean;
  onLabel: (label: string) => void;
  onRules: (rules: WorkflowRule[]) => void;
  onCombine: (combine: Combine) => void;
  onMove: (delta: number) => void;
  onRemove: (() => void) | null;
}> = ({ entry, index, labels, isNew, onLabel, onRules, onCombine, onMove, onRemove }) => {
  const field = `config.cases.${index}`;
  const [open, setOpen] = useRevealOpen([field], labels.length === 1 || isNew);
  const note = caseLabelNote(labels, index);
  const labelMessages = useFieldMessages(`${field}.label`);
  return (
    <FieldAnchor field={field}>
      <Item
        lead={<ItemIndex>{index + 1}</ItemIndex>}
        title={
          <FieldAnchor field={`${field}.label`}>
            <TextInput
              value={entry.label}
              aria-label={`Case ${index + 1} label`}
              placeholder={`case ${index + 1}`}
              invalid={labelMessages.error !== null}
              onValue={onLabel}
              className={ITEM_NAME_INPUT}
            />
          </FieldAnchor>
        }
        messages={
          <>
            <Messages error={labelMessages.error} warning={labelMessages.warning ?? note.warning} />
            {note.hint ? <Hint>{note.hint}</Hint> : null}
          </>
        }
        problems={useSectionProblems([field])}
        open={open}
        onOpenChange={setOpen}
        contents={`the rules of case ${index + 1}`}
        summary={<code className="font-mono text-micro text-neutral-400">{rulesSummary(entry.combine, entry.rules)}</code>}
        actions={{
          name: `case ${index + 1}`,
          index,
          count: labels.length,
          onMove,
          onRemove,
          keepReason: "A Switch keeps at least one case"
        }}
      >
        <FieldAnchor field={`${field}.rules`}>
          <RuleList
            rules={entry.rules}
            combine={entry.combine}
            fieldPrefix={`${field}.rules`}
            lead="When"
            onRules={onRules}
            onCombine={onCombine}
          />
        </FieldAnchor>
      </Item>
    </FieldAnchor>
  );
};

export const SwitchSettings: React.FC = () => {
  const { node, editor, workflow, readOnly } = useInspector();
  const setConfig = useConfigSetter<SwitchConfig>();
  const config = node.config as SwitchConfig;

  // A stable key per case, so a card's open state follows its case when cases move.
  const nextKey = useRef(config.cases.length);
  const [keys, setKeys] = useState<number[]>(() => config.cases.map((_, index) => index));
  const [added, setAdded] = useState<ReadonlySet<number>>(() => new Set());
  const focus = useMoveFocus(config.cases);
  if (keys.length !== config.cases.length) {
    // Cases added or removed elsewhere (undo, another client): keep the first keys, mint the rest.
    const fitted = keys.slice(0, config.cases.length);
    while (fitted.length < config.cases.length) fitted.push((nextKey.current += 1));
    setKeys(fitted);
  }

  /** Remove or reorder cases and keep every edge on the case it was drawn from. */
  const reorder = (cases: SwitchCase[], mapping: (index: number) => number | null): void => {
    if (readOnly) return;
    editor.change(
      (draft) => {
        const withCases = updateNode(draft, node.id, (current) => ({ ...current, config: { ...(current.config as SwitchConfig), cases } }) as typeof current);
        const edges = withCases.edges.flatMap((edge) => {
          if (edge.source !== node.id) return [edge];
          const match = /^case:(\d+)$/.exec(edge.sourceHandle);
          if (!match) return [edge];
          const to = mapping(Number(match[1]));
          return to === null ? [] : [{ ...edge, sourceHandle: `case:${to}` }];
        });
        return { ...withCases, edges };
      },
      { coalesce: null }
    );
  };

  const move = (index: number, delta: number): void => {
    const target = index + delta;
    if (readOnly || target < 0 || target >= config.cases.length) return;
    const cases = [...config.cases];
    [cases[index], cases[target]] = [cases[target]!, cases[index]!];
    reorder(cases, (from) => (from === index ? target : from === target ? index : from));
    if (keys[index] !== undefined) focus.moved(keys[index], delta);
    const moved = [...keys];
    [moved[index], moved[target]] = [moved[target]!, moved[index]!];
    setKeys(moved);
  };

  const remove = (index: number): void => {
    if (readOnly) return;
    reorder(
      config.cases.filter((_, i) => i !== index),
      (from) => (from === index ? null : from > index ? from - 1 : from)
    );
    setKeys(keys.filter((_, i) => i !== index));
  };

  const addCase = (): void => {
    if (readOnly) return;
    const key = (nextKey.current += 1);
    setKeys([...keys, key]);
    setAdded(new Set([...added, key]));
    setConfig(
      { cases: [...config.cases, { label: `Case ${config.cases.length + 1}`, combine: "all", rules: [{ left: "{{ input }}", op: "equals", right: "" }] }] },
      "add-case"
    );
  };

  const setFallback = (fallback: boolean): void => {
    if (readOnly || fallback === config.fallback) return;
    editor.change((draft) => {
      const next = updateNode(draft, node.id, (current) => ({ ...current, config: { ...(current.config as SwitchConfig), fallback } }) as typeof current);
      // Without its "default" output, the edges drawn from it go too.
      return fallback ? next : { ...next, edges: next.edges.filter((edge) => !(edge.source === node.id && edge.sourceHandle === "default")) };
    });
  };

  const labels = config.cases.map((entry) => entry.label);
  const defaultEdges = workflow.edges.filter((edge) => edge.source === node.id && edge.sourceHandle === "default").length;
  const updateCase = (index: number, patch: Partial<SwitchCase>, key: string): void =>
    setConfig({ cases: config.cases.map((current, i) => (i === index ? { ...current, ...patch } : current)) }, `${key}-${index}`);

  return (
    <>
      <InspectorSection
        title="Cases"
        anchors={["config.cases"]}
        defaultOpen
        description="The first case that matches picks the output."
        help={<RulesGuide />}
        summary={`${config.cases.length} ${config.cases.length === 1 ? "case" : "cases"}: ${config.cases.map((entry, index) => caseOutputName(entry.label, index)).join(", ")}`}
      >
        <div ref={focus.ref} className="space-y-2">
          <ItemList label="Cases, in the order checked">
            {config.cases.map((entry, index) => (
              <div key={keys[index] ?? `extra-${index}`} data-item={keys[index]}>
                <CaseItem
                  entry={entry}
                  index={index}
                  labels={labels}
                  isNew={keys[index] !== undefined && added.has(keys[index]!)}
                  onLabel={(label) => updateCase(index, { label }, "case-label")}
                  onRules={(rules) => updateCase(index, { rules }, "case-rules")}
                  onCombine={(combine) => {
                    if (combine !== entry.combine) updateCase(index, { combine }, "case-combine");
                  }}
                  onMove={(delta) => move(index, delta)}
                  onRemove={config.cases.length > 1 ? () => remove(index) : null}
                />
              </div>
            ))}
          </ItemList>
          <SmallButton variant="ghost" icon={<Plus size={13} />} onClick={addCase} className="-ml-1">
            Add a case
          </SmallButton>
        </div>
      </InspectorSection>
      <InspectorSection title="When no case matches" anchors={["config.fallback"]} collapsible={false}>
        <FieldAnchor field="config.fallback" className="space-y-1.5">
          <Segmented<"default" | "skip">
            label="When no case matches"
            value={config.fallback ? "default" : "skip"}
            onChange={(value) => setFallback(value === "default")}
            options={[
              { id: "default", label: "Default output", description: "Connect it to what should happen then." },
              { id: "skip", label: "Skip the rest", description: "Nothing after this block runs; the rest of the run carries on." }
            ]}
          />
          {config.fallback && defaultEdges > 0 ? (
            <Hint>
              “Skip the rest” removes the {defaultEdges === 1 ? "connection" : `${defaultEdges} connections`} from the default output.
            </Hint>
          ) : null}
        </FieldAnchor>
      </InspectorSection>
    </>
  );
};

const MERGE_JOINING = blockGuideSection("merge", "Joining")?.items ?? [];
/** What each Merge mode does (the shared guide's Joining facts). */
const MERGE_GUIDE = {
  all: guideItemText(MERGE_JOINING, "all") ?? "",
  first: guideItemText(MERGE_JOINING, "first") ?? ""
};

export const MergeSettings: React.FC = () => {
  const { node, workflow } = useInspector();
  const setConfig = useConfigSetter<{ mode: "all" | "first" }>();
  const config = node.config as { mode: "all" | "first" };
  const names = incomingBlockNames(workflow, node.id);
  const reference = `{{ nodes.${node.name}.output.${names[0] ?? "BlockA"} }}`;
  return (
    <InspectorSection anchors={["config.mode"]} collapsible={false}>
      <FieldAnchor field="config.mode">
        <Field label="When it goes on">
          <Segmented<"all" | "first">
            label="When it goes on"
            value={config.mode}
            onChange={(mode) => setConfig({ mode }, "mode")}
            options={[
              { id: "all", label: "After every branch", description: <GuideText text={MERGE_GUIDE.all} /> },
              { id: "first", label: "After the first", description: <GuideText text={MERGE_GUIDE.first} /> }
            ]}
          />
        </Field>
      </FieldAnchor>
      <div className="space-y-1.5">
        <GroupLabel>What it outputs</GroupLabel>
        <pre className="overflow-x-auto rounded-md bg-neutral-900/60 px-2.5 py-2 font-mono text-micro leading-4 text-neutral-300">
          {mergeOutputExample(names)}
        </pre>
        <Hint>
          One entry per branch that arrived, by block name{config.mode === "first" ? ": usually just one" : ""}.
          {names.length < 2 ? " Wire two or more branches into it." : null}
        </Hint>
      </div>
      <div className="space-y-1.5">
        <GroupLabel>Read one branch as</GroupLabel>
        <CopyChip text={reference} />
      </div>
    </InspectorSection>
  );
};

type StopConfig = { as: "success" | "failure"; message?: string; value?: string };

const STOP_ENDING = blockGuideSection("stop", "Ending")?.items ?? [];
/** What a Stop's final output and message are (the shared guide's Ending facts). */
const STOP_GUIDE = {
  value: guideItemText(STOP_ENDING, "value") ?? "",
  message: guideItemText(STOP_ENDING, "message") ?? ""
};

export const StopSettings: React.FC = () => {
  const { node, scope } = useInspector();
  const setConfig = useConfigSetter<StopConfig>();
  const config = node.config as StopConfig;
  const message = useFieldMessages("config.message");
  const value = useFieldMessages("config.value");
  return (
    <InspectorSection
      anchors={["config.as", "config.message", "config.value"]}
      collapsible={false}
    >
      <FieldAnchor field="config.as">
        <Field label="End the run as">
          <Segmented<StopConfig["as"]>
            label="End the run as"
            value={config.as}
            onChange={(as) => setConfig({ as }, "as")}
            options={[
              { id: "success", label: "Success", description: "Shown as Stopped. Blocks still running in other branches are cancelled." },
              { id: "failure", label: "Failure", description: "Shown as Failed, with a notification when those are on. Blocks still running are cancelled." }
            ]}
          />
        </Field>
      </FieldAnchor>
      <ConfigField path="config.message" label="Message" optional hint={<GuideText text={STOP_GUIDE.message} />}>
        <TemplateEditor
          value={config.message ?? ""}
          onChange={(next) => setConfig({ message: next || undefined }, "message")}
          scope={scope}
          ariaLabel="Stop message"
          placeholder="Nothing new to do"
          invalid={message.error !== null}
        />
      </ConfigField>
      <ConfigField
        path="config.value"
        label="Final output"
        optional
        help={
          <>
            <p>
              <GuideText text={STOP_GUIDE.value} />
            </p>
            <p>It is what a Run workflow block that started this run gets as its output.</p>
          </>
        }
        hint="Left empty, this block's input is the final output."
      >
        <TemplateEditor
          value={config.value ?? ""}
          onChange={(next) => setConfig({ value: next || undefined }, "value")}
          scope={scope}
          ariaLabel="Final output"
          placeholder="{{ input }}"
          invalid={value.error !== null}
        />
      </ConfigField>
    </InspectorSection>
  );
};

export const WaitSettings: React.FC = () => {
  const { node, workflow } = useInspector();
  const setConfig = useConfigSetter<WaitConfig>();
  const config = node.config as WaitConfig;
  const minutes = useFieldMessages("config.minutes");
  const time = useFieldMessages("config.time");
  const timezone = useFieldMessages("config.timezone");
  const workflowZone = workflow.settings.timezone;
  const zones = useMemo(timeZones, []);
  return (
    <InspectorSection anchors={["config"]} collapsible={false}>
      <FieldAnchor field="config.kind">
        <Segmented
          label="Wait kind"
          value={config.kind}
          onChange={(kind) => {
            if (kind !== config.kind) setConfig((current) => waitConfigForKind(current, kind), "kind");
          }}
          options={[
            { id: "duration", label: "For a while", description: "Then it passes its input on." },
            { id: "until", label: "Until a time of day", description: "The next time the clock shows it, it passes its input on." }
          ]}
        />
      </FieldAnchor>
      {config.kind === "duration" ? (
        <ConfigField path="config.minutes" label="Wait for" hint="At most 7 days. It survives a restart of the daemon.">
          <DurationInput
            value={config.minutes}
            unit="minutes"
            units={["minutes", "hours", "days"]}
            onValue={(next) => {
              if (next !== undefined) setConfig((current) => ({ ...current, kind: "duration", minutes: next }) as WaitConfig, "minutes");
            }}
            min={0.1}
            max={7 * 24 * 60}
            invalid={minutes.error !== null}
            ariaLabel="Wait for"
          />
        </ConfigField>
      ) : (
        <>
          <ConfigField path="config.time" label="Time of day" hint="Past that time today, it waits until tomorrow.">
            <TimeInput
              value={config.time}
              onValue={(next) => setConfig((current) => ({ ...current, time: next }) as WaitConfig, "time")}
              invalid={time.error !== null}
              className="w-32"
            />
          </ConfigField>
          <ConfigField path="config.timezone" label="Time zone">
            <SelectInput
              value={config.timezone ?? ""}
              aria-invalid={timezone.error !== null || undefined}
              onValue={(zone) =>
                setConfig((current) => {
                  const { timezone: _previous, ...rest } = current as Extract<WaitConfig, { kind: "until" }>;
                  return (zone ? { ...rest, timezone: zone } : rest) as WaitConfig;
                }, "timezone")
              }
            >
              <option value="">The workflow's time zone ({timeZoneLabel(workflowZone)})</option>
              {/* A zone missing from this browser's list stays selectable, so it isn't silently replaced; valid aliases (Etc/UTC, US/Pacific) aren't "unknown". */}
              {config.timezone && !zones.includes(config.timezone) ? (
                <option value={config.timezone}>
                  {isValidTimeZone(config.timezone) ? timeZoneLabel(config.timezone) : `${config.timezone} (unknown)`}
                </option>
              ) : null}
              {zones.map((zone) => (
                <option key={zone} value={zone}>
                  {timeZoneLabel(zone)}
                </option>
              ))}
            </SelectInput>
          </ConfigField>
        </>
      )}
    </InspectorSection>
  );
};

/** What a Run workflow block starts and gets back (the shared guide's Child run facts). */
const CHILD_RUN = blockGuideSection("workflow", "Child run")?.items ?? [];

export const SubWorkflowSettings: React.FC = () => {
  const { node, workflow, scope } = useInspector();
  const setConfig = useConfigSetter<{ workflowId: string; input?: string }>();
  const config = node.config as { workflowId: string; input?: string };
  const state = useWorkflowsState();
  const currentProjectPath = useAppStore((app) => app.currentProject?.path ?? null);
  const input = useFieldMessages("config.input");
  const others = useMemo(
    () => [...state.summaries.values()].filter((summary) => summary.id !== workflow.id).sort((a, b) => a.name.localeCompare(b.name)),
    [state.summaries, workflow.id]
  );
  const unset = config.workflowId === UNSET_SUBWORKFLOW_ID;
  const target = unset ? undefined : others.find((other) => other.id === config.workflowId);
  const self = config.workflowId === workflow.id;
  const loaded = state.load.status === "loaded";
  const missing = !unset && !self && target === undefined && loaded;
  const placeholder = unset
    ? "Pick a workflow"
    : self
      ? "This workflow (it can't run itself)"
      : missing
        ? `Missing workflow (id ${config.workflowId})`
        : `Workflow ${config.workflowId} (loading…)`;
  return (
    <InspectorSection anchors={["config.workflowId", "config.input"]} collapsible={false}>
      <ConfigField
        path="config.workflowId"
        label="Workflow to run"
        help={
          <>
            <p>It runs to the end as its own run, linked to this one. It runs even while that workflow is off; its triggers don&apos;t matter.</p>
            <GuideItems items={CHILD_RUN.filter((item) => item.term !== "input")} />
          </>
        }
        hint={target?.description?.trim() || "It runs to the end; its final output becomes this block's output."}
        aside={
          target && currentProjectPath ? (
            // Opening it is navigation, not an edit: it works on a read-only workflow too.
            <ViewButton
              onClick={() => useAppStore.getState().openWorkflowTab(currentProjectPath, target.id, { title: target.name })}
              title={`Open “${target.name}” in a tab`}
              className={cn(
                "inline-flex shrink-0 items-center rounded-md font-medium text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700/70",
                ASIDE_BUTTON,
                FOCUS_RING
              )}
            >
              <ExternalLink size={12} aria-hidden />
              Open
            </ViewButton>
          ) : null
        }
      >
        <SelectInput value={config.workflowId} onValue={(workflowId) => setConfig({ workflowId }, "workflow")}>
          {target === undefined ? <option value={config.workflowId}>{placeholder}</option> : null}
          {others.map((other) => (
            <option key={other.id} value={other.id}>
              {other.name}
            </option>
          ))}
        </SelectInput>
      </ConfigField>
      {target && target.errorCount > 0 ? (
        <Messages
          className="-mt-2.5"
          warning={`“${target.name}” has ${target.errorCount === 1 ? "an error" : `${target.errorCount} errors`}; it won't start until ${target.errorCount === 1 ? "it's" : "they're"} fixed.`}
        />
      ) : null}
      <ConfigField
        path="config.input"
        label="Its input"
        optional
        help={
          <p>
            <GuideText text={guideItemText(CHILD_RUN, "input") ?? ""} />
          </p>
        }
        hint={
          <>
            Empty: this block's input. That workflow reads it as <CopyChip text="{{ trigger.input }}" className="align-middle" />
          </>
        }
      >
        <TemplateEditor
          value={config.input ?? ""}
          onChange={(next) => setConfig({ input: next || undefined }, "input")}
          scope={scope}
          ariaLabel="Input for the workflow"
          placeholder="{{ input }}"
          invalid={input.error !== null}
        />
      </ConfigField>
    </InspectorSection>
  );
};

const NOTE_SWATCH: Record<(typeof NOTE_COLORS)[number], string> = {
  yellow: "wf-note-yellow",
  blue: "wf-note-blue",
  green: "wf-note-green",
  pink: "wf-note-pink",
  purple: "wf-note-purple",
  neutral: "wf-note-neutral"
};

const NOTE_COLOR_LABEL: Record<(typeof NOTE_COLORS)[number], string> = {
  yellow: "Yellow",
  blue: "Blue",
  green: "Green",
  pink: "Pink",
  purple: "Purple",
  neutral: "Grey"
};

export const NoteSettings: React.FC = () => {
  const { node } = useInspector();
  const setConfig = useConfigSetter<{ text: string; color: (typeof NOTE_COLORS)[number] }>();
  const config = node.config as { text: string; color: (typeof NOTE_COLORS)[number] };
  return (
    <FormSection>
      <FieldAnchor field="config.text">
        <Field label="Text">
          <TextArea
            value={config.text}
            onValue={(text) => setConfig({ text }, "text")}
            rows={8}
            placeholder="What this part of the workflow does"
          />
        </Field>
      </FieldAnchor>
      <FieldAnchor field="config.color" className="space-y-1.5">
        <GroupLabel>Colour</GroupLabel>
        <div className="flex flex-wrap items-center gap-3 px-0.5 py-1" role="radiogroup" aria-label="Colour">
          {NOTE_COLORS.map((color) => (
            <button
              key={color}
              type="button"
              role="radio"
              aria-checked={config.color === color}
              aria-label={NOTE_COLOR_LABEL[color]}
              title={NOTE_COLOR_LABEL[color]}
              onClick={() => setConfig({ color }, "color")}
              className={cn(
                "h-6 w-6 rounded-full bg-[rgb(var(--wf-note)/0.55)] ring-offset-2 ring-offset-neutral-950 transition-shadow duration-150 [.wf-touch_&]:h-9 [.wf-touch_&]:w-9",
                FOCUS_RING,
                NOTE_SWATCH[color],
                config.color === color ? "ring-2 ring-accent" : "can-hover:hover:ring-2 can-hover:hover:ring-neutral-600"
              )}
            />
          ))}
        </div>
      </FieldAnchor>
    </FormSection>
  );
};
