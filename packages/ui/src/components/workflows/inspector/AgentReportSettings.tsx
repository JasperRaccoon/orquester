/**
 * The agent block's Result section (spec 2026-11-10 §5.1): named outcomes —
 * each its own output on the canvas, in this order — and typed outputs the
 * agent reports with `report_step_result`. The id of an outcome is its
 * handle, so the edits go through `outcomes-edit` (connections follow a
 * renamed outcome, a removed one's go, turning outcomes on moves the
 * `success` connections to the first). Ids and names stay valid as typed; a
 * draft that cannot be one is shown with why, and reverts on leaving the
 * field.
 */

import React, { useRef, useState } from "react";
import { Plus } from "lucide-react";

import { WORKFLOW_LIMITS, type AgentBlockConfig, type WorkflowOutcomeDecl, type WorkflowOutputDecl, type WorkflowOutputType } from "@orquester/api";
import { WORKFLOW_OUTPUT_TYPES } from "@orquester/config";

import { cn } from "../../../lib/cn";
import {
  canAddOutcome,
  canAddOutput,
  canRemoveOutcome,
  disableOutcomes,
  enableOutcomes,
  moveOutcome,
  newOutcome,
  newOutput,
  parseEnumValues,
  removeOutcome,
  renameOutcome,
  reportSummary,
  toOutputName,
  withOutputType
} from "../../../lib/workflows/outcomes-edit";
import { CopyChip, Field, SelectInput, SmallButton, TextArea, TextInput, ToggleRow } from "../ui/controls";
import { GroupLabel, Hint, Item, ITEM_NAME_INPUT, ItemIndex, ItemList, Messages, useMoveFocus } from "./form";
import {
  FieldAnchor,
  InspectorSection,
  useConfigSetter,
  useFieldMessages,
  useInspector,
  useRevealOpen,
  useSectionProblems
} from "./inspector-context";

const OUTPUT_TYPE_LABELS: Record<WorkflowOutputType, string> = {
  string: "Text",
  number: "Number",
  boolean: "Yes / no",
  enum: "One of a list",
  json: "Any JSON"
};

/**
 * A stable key per row, so a row's drafts follow its entry when entries move or
 * go (as the inputs and gate choices do). Rows added or removed elsewhere (undo,
 * another client) keep the first keys and mint the rest.
 */
function useRowKeys(count: number): { keys: readonly number[]; isNew: (key: number) => boolean; add: () => void; move: (index: number, delta: number) => void; remove: (index: number) => void } {
  const nextKey = useRef(count);
  // Rows this form added: their settings start open.
  const added = useRef(new Set<number>());
  const [keys, setKeys] = useState<number[]>(() => Array.from({ length: count }, (_, index) => index));
  if (keys.length !== count) {
    const fitted = keys.slice(0, count);
    while (fitted.length < count) fitted.push((nextKey.current += 1));
    setKeys(fitted);
  }
  return {
    keys,
    isNew: (key) => added.current.has(key),
    add: () => {
      const key = (nextKey.current += 1);
      added.current.add(key);
      setKeys([...keys, key]);
    },
    move: (index, delta) => {
      const target = index + delta;
      if (target < 0 || target >= keys.length) return;
      const moved = [...keys];
      [moved[index], moved[target]] = [moved[target]!, moved[index]!];
      setKeys(moved);
    },
    remove: (index) => setKeys(keys.filter((_, i) => i !== index))
  };
}

/** A name/id field that keeps what is typed while it cannot be applied, and says why. */
const DraftNameInput: React.FC<{
  value: string;
  ariaLabel: string;
  /** Apply the typed text; false when it cannot be (the draft stays, with `refusal`). */
  apply: (text: string) => boolean;
  refusal: string;
  invalid?: boolean;
  /** The field's own look (an item's name in its row). */
  inputClassName?: string;
}> = ({ value, ariaLabel, apply, refusal, invalid, inputClassName }) => {
  const [draft, setDraft] = useState<string | null>(null);
  const refused = draft !== null && draft !== value;
  return (
    <div className="min-w-0">
      <TextInput
        value={draft ?? value}
        aria-label={ariaLabel}
        invalid={invalid || refused}
        onValue={(text) => {
          const applied = apply(text);
          setDraft(applied ? null : text);
        }}
        onBlur={() => setDraft(null)}
        className={cn("font-mono text-xs", inputClassName)}
      />
      {refused ? <Messages warning={refusal} className="mt-1" /> : null}
    </div>
  );
};

type RowProps = {
  /** The row's stable key (its focus follows it when it moves). */
  rowKey: number;
  isNew: boolean;
  /** The row moved by `delta` (its key follows it). */
  onMoved: (delta: -1 | 1) => void;
  /** The row was removed (its key goes with it). */
  onRemoved: () => void;
};

const OutcomeRow: React.FC<{ outcome: WorkflowOutcomeDecl; index: number; count: number; outcomes: readonly WorkflowOutcomeDecl[] } & RowProps> = ({
  outcome,
  index,
  count,
  outcomes,
  rowKey,
  isNew,
  onMoved,
  onRemoved
}) => {
  const { editor, node, readOnly, workflow } = useInspector();
  const setConfig = useConfigSetter<AgentBlockConfig>();
  const field = `config.outcomes.${index}`;
  const [open, setOpen] = useRevealOpen([field], isNew);
  const counts = useSectionProblems([field]);
  const idMessages = useFieldMessages(`${field}.id`);
  const descriptionMessages = useFieldMessages(`${field}.description`);
  const connections = workflow.edges.filter((edge) => edge.source === node.id && edge.sourceHandle === `outcome:${outcome.id}`).length;
  const strip = (patch: { label?: string; description?: string }, key: string): void =>
    setConfig((current) => {
      const outcomesNow = (current.outcomes ?? []).map((entry, i) => {
        if (i !== index) return entry;
        const next: WorkflowOutcomeDecl = { ...entry, ...patch };
        if (!next.label) delete next.label;
        if (!next.description) delete next.description;
        return next;
      });
      return { ...current, outcomes: outcomesNow };
    }, `${key}-${index}`);
  return (
    <FieldAnchor field={field} item={rowKey}>
      <Item
        lead={<ItemIndex>{index + 1}</ItemIndex>}
        title={
          <TextInput
            value={outcome.label ?? ""}
            aria-label={`Outcome ${index + 1} label`}
            maxLength={WORKFLOW_LIMITS.labelChars}
            placeholder={outcome.id}
            onValue={(label) => strip({ label }, "outcome-label")}
            className={ITEM_NAME_INPUT}
          />
        }
        problems={counts}
        open={open}
        onOpenChange={setOpen}
        contents={`the settings of outcome ${index + 1}`}
        summary={
          <>
            <code className="font-mono text-neutral-400">{outcome.id}</code>
            {outcome.description ? ` · ${outcome.description}` : connections === 0 ? " · not connected" : null}
          </>
        }
        actions={{
          name: `outcome ${index + 1}`,
          index,
          count,
          onMove: (delta) => {
            onMoved(delta);
            editor.change((draft) => moveOutcome(draft, node.id, index, delta), { coalesce: null });
          },
          onRemove: canRemoveOutcome(outcomes)
            ? () => {
                onRemoved();
                editor.change((draft) => removeOutcome(draft, node.id, index), { coalesce: null });
              }
            : null,
          keepReason: `A block that branches keeps at least ${WORKFLOW_LIMITS.outcomes.min} outcomes`,
          removeLabel: `Remove outcome ${index + 1}${connections > 0 ? ` and its ${connections === 1 ? "connection" : `${connections} connections`}` : ""}`
        }}
      >
        <Field label="Id" hint="The agent reports this id." error={idMessages.error} warning={idMessages.warning}>
          <DraftNameInput
            value={outcome.id}
            ariaLabel={`Outcome ${index + 1} id`}
            invalid={idMessages.error !== null}
            refusal="An id starts with a lowercase letter (then letters, digits or _) and differs from the others."
            apply={(text) => {
              if (readOnly) return false;
              let applied = false;
              editor.change(
                (draft) => {
                  const next = renameOutcome(draft, node.id, index, text);
                  applied = next !== null;
                  return next ?? draft;
                },
                { coalesce: `config:${node.id}:outcome-id-${index}` }
              );
              return applied;
            }}
          />
        </Field>
        <Field label="When to pick it" optional error={descriptionMessages.error} warning={descriptionMessages.warning}>
          <TextArea
            value={outcome.description ?? ""}
            rows={1}
            autosize
            maxRows={4}
            maxLength={WORKFLOW_LIMITS.inputDescriptionChars}
            aria-label={`Outcome ${index + 1} description`}
            placeholder="A note the agent reads"
            onValue={(description) => strip({ description }, "outcome-description")}
          />
        </Field>
      </Item>
    </FieldAnchor>
  );
};

const OutputRow: React.FC<{ output: WorkflowOutputDecl; index: number; count: number } & RowProps> = ({ output, index, count, rowKey, isNew, onMoved, onRemoved }) => {
  const { readOnly } = useInspector();
  const setConfig = useConfigSetter<AgentBlockConfig>();
  const field = `config.outputs.${index}`;
  const [open, setOpen] = useRevealOpen([field], isNew);
  const counts = useSectionProblems([field]);
  const nameMessages = useFieldMessages(`${field}.name`);
  const valuesMessages = useFieldMessages(`${field}.values`);
  const descriptionMessages = useFieldMessages(`${field}.description`);
  const [valuesDraft, setValuesDraft] = useState<string | null>(null);
  const replace = (next: (current: WorkflowOutputDecl, all: readonly WorkflowOutputDecl[]) => WorkflowOutputDecl | null, key: string): boolean => {
    let applied = false;
    setConfig((current) => {
      const all = current.outputs ?? [];
      const entry = all[index];
      if (!entry) return current;
      const changed = next(entry, all);
      if (changed === null) return current;
      applied = true;
      return { ...current, outputs: all.map((item, i) => (i === index ? changed : item)) };
    }, `${key}-${index}`);
    return applied;
  };
  const move = (delta: -1 | 1): void => {
    onMoved(delta);
    setConfig((current) => {
      const all = [...(current.outputs ?? [])];
      const target = index + delta;
      if (target < 0 || target >= all.length) return current;
      [all[index], all[target]] = [all[target]!, all[index]!];
      return { ...current, outputs: all };
    }, `output-move-${index}`);
  };
  const remove = (): void => {
    onRemoved();
    setConfig((current) => {
      const all = (current.outputs ?? []).filter((_, i) => i !== index);
      const { outputs: _outputs, ...rest } = current;
      return all.length > 0 ? { ...current, outputs: all } : (rest as AgentBlockConfig);
    }, `output-remove-${index}`);
  };
  return (
    <FieldAnchor field={field} item={rowKey}>
      <Item
        title={
          <DraftNameInput
            inputClassName={ITEM_NAME_INPUT}
            value={output.name}
            ariaLabel={`Output ${index + 1} name`}
            invalid={nameMessages.error !== null}
            refusal="A name starts with a letter (then letters, digits or _) and differs from the others."
            apply={(text) => {
              if (readOnly) return false;
              return replace((current, all) => {
                const name = toOutputName(text);
                if (name === null || all.some((item, i) => i !== index && item.name === name)) return null;
                return { ...current, name };
              }, "output-name");
            }}
          />
        }
        messages={<Messages error={nameMessages.error} />}
        problems={counts}
        open={open}
        onOpenChange={setOpen}
        contents={`the settings of output ${output.name}`}
        summary={[
          output.type === "enum" && output.values?.length ? output.values.join(", ") : OUTPUT_TYPE_LABELS[output.type],
          output.required === false ? "optional" : null,
          output.description
        ]
          .filter(Boolean)
          .join(" · ")}
        actions={{ name: `output ${output.name}`, index, count, onMove: move, onRemove: remove }}
      >
        <Field label="Type">
          <SelectInput value={output.type} onValue={(type) => replace((current) => withOutputType(current, type as WorkflowOutputType), "output-type")}>
            {WORKFLOW_OUTPUT_TYPES.map((type) => (
              <option key={type} value={type}>
                {OUTPUT_TYPE_LABELS[type]}
              </option>
            ))}
          </SelectInput>
        </Field>
        {output.type === "enum" ? (
          <FieldAnchor field={`${field}.values`}>
            <Field label="Allowed values" hint="Separate them with commas or new lines." error={valuesMessages.error} warning={valuesMessages.warning}>
              <TextArea
                value={valuesDraft ?? (output.values ?? []).join(", ")}
                rows={1}
                autosize
                maxRows={4}
                aria-label={`Allowed values of ${output.name}`}
                invalid={valuesMessages.error !== null}
                onValue={(text) => {
                  setValuesDraft(text);
                  replace((current) => ({ ...current, values: parseEnumValues(text) }), "output-values");
                }}
                onBlur={() => setValuesDraft(null)}
              />
            </Field>
          </FieldAnchor>
        ) : null}
        <ToggleRow
          checked={output.required !== false}
          onChange={(required) =>
            replace((current) => {
              const { required: _required, ...rest } = current;
              return required ? rest : { ...rest, required: false };
            }, "output-required")
          }
          label="Required"
          description={output.required !== false ? "A report without it is refused." : "The agent may leave it out."}
          disabled={readOnly}
        />
        <Field label="What to put here" optional error={descriptionMessages.error} warning={descriptionMessages.warning}>
          <TextArea
            value={output.description ?? ""}
            rows={1}
            autosize
            maxRows={4}
            maxLength={WORKFLOW_LIMITS.inputDescriptionChars}
            aria-label={`Description of ${output.name}`}
            placeholder="A note the agent reads"
            onValue={(description) =>
              replace((current) => {
                const { description: _description, ...rest } = current;
                return description ? { ...rest, description } : rest;
              }, "output-description")
            }
          />
        </Field>
      </Item>
    </FieldAnchor>
  );
};

/** The agent block's Result section: outcomes (its outputs on the canvas) and typed outputs. */
export const AgentReportSection: React.FC<{ config: AgentBlockConfig }> = ({ config }) => {
  const { editor, node, readOnly } = useInspector();
  const setConfig = useConfigSetter<AgentBlockConfig>();
  const outcomes = config.outcomes ?? [];
  const outputs = config.outputs ?? [];
  const outcomesMessages = useFieldMessages("config.outcomes");
  const outputsMessages = useFieldMessages("config.outputs");
  const hasOutcomes = config.outcomes !== undefined;
  const outcomeKeys = useRowKeys(outcomes.length);
  const outputKeys = useRowKeys(outputs.length);
  const outcomeFocus = useMoveFocus(config.outcomes);
  const outputFocus = useMoveFocus(config.outputs);
  return (
    <InspectorSection
      title="Result"
      anchors={["config.outcomes", "config.outputs"]}
      summary={reportSummary(config)}
      help={
        <>
          <p>Outcomes give the block one output per result, so the run can branch on the agent's judgment. Outputs are typed values it hands on.</p>
          <p>With either, the agent has to report them before it ends. If it doesn't, it is reminded once, then the block fails.</p>
        </>
      }
      sticky
    >
      <ToggleRow
        checked={hasOutcomes}
        onChange={(on) => editor.change((draft) => (on ? enableOutcomes(draft, node.id) : disableOutcomes(draft, node.id)), { coalesce: null })}
        label="Branch on outcomes"
        description={hasOutcomes ? "The agent picks one; each is its own output on the canvas." : "Give the block one output per result the agent can report."}
        disabled={readOnly}
      />
      {hasOutcomes ? (
        <FieldAnchor field="config.outcomes" className="space-y-2">
          <Messages error={outcomesMessages.error} />
          <div ref={outcomeFocus.ref}>
            <ItemList label="Outcomes">
              {outcomes.map((outcome, index) => {
                const key = outcomeKeys.keys[index] ?? -1 - index;
                return (
                  <OutcomeRow
                    key={key}
                    rowKey={key}
                    isNew={outcomeKeys.isNew(key)}
                    outcome={outcome}
                    index={index}
                    count={outcomes.length}
                    outcomes={outcomes}
                    onMoved={(delta) => {
                      outcomeFocus.moved(key, delta);
                      outcomeKeys.move(index, delta);
                    }}
                    onRemoved={() => outcomeKeys.remove(index)}
                  />
                );
              })}
            </ItemList>
          </div>
          <SmallButton
            variant="ghost"
            icon={<Plus size={13} />}
            className="-ml-1"
            disabled={readOnly || !canAddOutcome(outcomes)}
            onClick={() => {
              outcomeKeys.add();
              setConfig((current) => ({ ...current, outcomes: [...(current.outcomes ?? []), newOutcome(current.outcomes ?? [])] }), "add-outcome");
            }}
          >
            Add an outcome
          </SmallButton>
        </FieldAnchor>
      ) : null}
      <FieldAnchor field="config.outputs" className="space-y-2">
        <GroupLabel>Outputs</GroupLabel>
        <Messages error={outputsMessages.error} />
        {outputs.length === 0 ? (
          <Hint>Typed values the agent reports, for the blocks after it.</Hint>
        ) : (
          <div ref={outputFocus.ref}>
            <ItemList label="Outputs">
              {outputs.map((output, index) => {
                const key = outputKeys.keys[index] ?? -1 - index;
                return (
                  <OutputRow
                    key={key}
                    rowKey={key}
                    isNew={outputKeys.isNew(key)}
                    output={output}
                    index={index}
                    count={outputs.length}
                    onMoved={(delta) => {
                      outputFocus.moved(key, delta);
                      outputKeys.move(index, delta);
                    }}
                    onRemoved={() => outputKeys.remove(index)}
                  />
                );
              })}
            </ItemList>
          </div>
        )}
        {outputs.length > 0 ? (
          <Hint>
            Read one as{" "}
            <CopyChip text={`{{ nodes.${node.name}.output.outputs.${outputs[0]!.name} }}`} className="align-middle" />
          </Hint>
        ) : null}
        <SmallButton
          variant="ghost"
          icon={<Plus size={13} />}
          className="-ml-1"
          disabled={readOnly || !canAddOutput(outputs)}
          onClick={() => {
            outputKeys.add();
            setConfig((current) => ({ ...current, outputs: [...(current.outputs ?? []), newOutput(current.outputs ?? [])] }), "add-output");
          }}
        >
          Add an output
        </SmallButton>
      </FieldAnchor>
    </InspectorSection>
  );
};
