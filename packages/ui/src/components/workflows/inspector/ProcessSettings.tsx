/**
 * The forms of the blocks that run something (workflows spec §4, §5.6, §7.2):
 * Code (a JavaScript module in the sandbox), Shell (a script, with values
 * passed only through environment variables) and HTTP (a request, templates
 * and secrets welcome). Each section says what it holds while collapsed, and
 * every field validation can point at is anchored, so picking a problem opens
 * and focuses it.
 */

import React, { useId, useRef, useState } from "react";
import { KeyRound, Maximize2 } from "lucide-react";

import {
  hasTemplate,
  WORKFLOW_CODE_ARGUMENT_NAMES,
  WORKFLOW_CODE_ARGUMENTS,
  WORKFLOW_CODE_SIGNATURE,
  WORKFLOW_LIMITS,
  type CodeBlockConfig,
  type HttpBlockConfig,
  type ShellBlockConfig
} from "@orquester/api";
import { HTTP_METHODS } from "@orquester/config";

import { cn } from "../../../lib/cn";
import { nodeSummary } from "../../../lib/workflows/catalog-ui";
import { formatMinutes, formatSeconds } from "../../../lib/workflows/durations";
import { blockGuideSection, blockGuideSections, guideItemText } from "../../../lib/workflows/guide-text";
import {
  codeLimitsSummary,
  ENV_NAME_PATTERN,
  envRowProblem,
  formatMemoryMb,
  httpBodySummary,
  httpConfigWithBodyKind,
  httpRequestSummary,
  httpResponseSummary,
  httpTimeout,
  jsonBodyProblem,
  methodSendsBody,
  parseStatusList,
  planShellEnvVariables,
  processTimeout,
  requestRowProblem,
  shellLimitsSummary,
  statusListProblem,
  statusListText,
  successStatusesForMode,
  type HttpBodyKind
} from "../../../lib/workflows/process-settings";
import { Editor } from "../../files/Editor";
import { Button } from "../../ui/button";
import { Dropdown, DropdownEmpty, DropdownItem, DropdownLabel, DropdownSeparator } from "../../ui/dropdown";
import { Modal, ModalCloseButton } from "../../ui/modal";
import { FullScreenEditor } from "../phone/FullScreenEditor";
import { usePhoneLayout } from "../phone/phone-context";
import {
  Callout,
  CopyChip,
  Disclosure,
  DurationInput,
  Field,
  KeyValueTable,
  NumberInput,
  ProblemBadge,
  Segmented,
  SelectInput,
  TextInput,
  ToggleRow,
  useReadOnly,
  ViewButton,
  type KeyValueRow
} from "../ui/controls";
import { GuideItems, GuideSections, GuideText } from "../ui/GuideText";
import { Hint, OpenLargerButton } from "./form";
import {
  ConfigField,
  fieldMessages,
  FieldAnchor,
  InspectorSection,
  useConfigSetter,
  useFieldMessages,
  useInspector,
  useRevealOpen,
  useSectionProblems
} from "./inspector-context";
import { TemplateEditor } from "./TemplateEditor";

/** Insert `{{ secrets.NAME }}` into a field: a small menu of the workflow's secret names. */
const SecretPicker: React.FC<{ onPick: (reference: string) => void }> = ({ onPick }) => {
  const { secretNames, openSecrets } = useInspector();
  return (
    <Dropdown
      align="right"
      width="w-56"
      ariaLabel="Insert a secret"
      triggerClassName="rounded-md"
      trigger={
        <span
          title="Insert a secret"
          className="inline-flex h-8 w-7 items-center justify-center rounded-md text-neutral-500 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 [.wf-touch_&]:h-10 [.wf-touch_&]:w-10"
        >
          <KeyRound size={14} aria-hidden />
        </span>
      }
    >
      <DropdownLabel>Insert a secret</DropdownLabel>
      {secretNames.length === 0 ? <DropdownEmpty>No secrets yet</DropdownEmpty> : null}
      {secretNames.map((name) => (
        <DropdownItem key={name} onClick={() => onPick(`{{ secrets.${name} }}`)}>
          <span className="font-mono text-xs">{name}</span>
        </DropdownItem>
      ))}
      <DropdownSeparator />
      <DropdownItem icon={<KeyRound size={13} />} onClick={openSecrets}>
        Manage secrets…
      </DropdownItem>
    </Dropdown>
  );
};

const CodeModal: React.FC<{
  open: boolean;
  onClose: () => void;
  title: string;
  filename: string;
  subtitle: string;
  value: string;
  onChange: (value: string) => void;
}> = ({ open, onClose, title, filename, subtitle, value, onChange }) => {
  const phone = usePhoneLayout();
  const readOnly = useReadOnly();
  if (phone) {
    return (
      <FullScreenEditor open={open} onClose={onClose} title={title} subtitle={subtitle} templates={false}>
        {() => <Editor filename={filename} value={value} onChange={onChange} readOnly={readOnly} />}
      </FullScreenEditor>
    );
  }
  return (
    <Modal open={open} onClose={onClose} className="h-[86dvh] max-w-5xl flex-col">
      <div className="flex h-12 shrink-0 items-center justify-between gap-2 border-b border-neutral-800/70 px-4">
        <div className="min-w-0 truncate text-read font-semibold text-neutral-50" title={title}>
          {title}
        </div>
        <ModalCloseButton onClose={onClose} />
      </div>
      <div className="min-h-0 flex-1" data-keyboard-surface="" onKeyDown={(event) => event.stopPropagation()}>
        <Editor filename={filename} value={value} onChange={onChange} readOnly={readOnly} />
      </div>
    </Modal>
  );
};

/**
 * A fixed-height code editor and its large version (`expanded`, opened by the
 * `OpenLargerButton` in its label's row). On a read-only workflow the code can
 * still be read, not edited.
 */
const CodeBox: React.FC<{
  filename: string;
  value: string;
  onChange: (value: string) => void;
  title: string;
  /** What the code is, under the title of the full-screen editor ("JavaScript module", "bash"). */
  subtitle: string;
  height?: number;
  invalid?: boolean;
  expanded: boolean;
  onExpandedChange: (expanded: boolean) => void;
}> = ({ filename, value, onChange, title, subtitle, height = 260, invalid, expanded, onExpandedChange }) => {
  const phone = usePhoneLayout();
  const readOnly = useReadOnly();
  if (phone) {
    // A phone edits code full screen, with the key bar; here, what it holds.
    const lines = value.split("\n");
    return (
      <div className="space-y-1.5">
        <ViewButton
          onClick={() => onExpandedChange(true)}
          aria-label={`${readOnly ? "View" : "Edit"} ${title}`}
          className={cn(
            "relative block w-full overflow-hidden rounded-lg border bg-neutral-900/60 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent",
            invalid ? "border-danger/60" : "border-neutral-700/80 active:border-neutral-600"
          )}
        >
          {/* The code, then its footer in a row of its own: a short script stays fully
              readable; a long one fades out. */}
          <span className="relative block">
            <pre className="max-h-[168px] overflow-hidden px-3 py-2.5 font-mono text-xs leading-5 text-neutral-300">
              {value.trim() ? lines.slice(0, 8).join("\n") : <span className="text-neutral-600">Empty</span>}
            </pre>
            {lines.length > 8 && (
              <span aria-hidden className="pointer-events-none absolute inset-x-0 bottom-0 h-10 bg-gradient-to-t from-neutral-900 to-transparent" />
            )}
          </span>
          <span className="flex items-center justify-between gap-3 border-t border-neutral-800/70 px-3 py-1">
            <span className="text-xs tabular-nums text-neutral-500">
              {lines.length} {lines.length === 1 ? "line" : "lines"}
            </span>
            <span className="inline-flex h-9 items-center gap-1.5 text-ui font-medium text-accent">
              <Maximize2 size={14} aria-hidden /> {readOnly ? "View" : "Edit"}
            </span>
          </span>
        </ViewButton>
        <CodeModal open={expanded} onClose={() => onExpandedChange(false)} title={title} filename={filename} subtitle={subtitle} value={value} onChange={onChange} />
      </div>
    );
  }
  return (
    <>
      <div
        className={cn(
          "overflow-hidden rounded-md border transition-colors duration-150",
          invalid ? "border-danger/60" : "border-neutral-700/80 focus-within:border-accent"
        )}
        style={{ height }}
        onKeyDown={(event) => event.stopPropagation()}
      >
        <Editor filename={filename} value={value} onChange={onChange} readOnly={readOnly} />
      </div>
      <CodeModal open={expanded} onClose={() => onExpandedChange(false)} title={title} filename={filename} subtitle={subtitle} value={value} onChange={onChange} />
    </>
  );
};

const CODE_EXAMPLE = "export default async function ({ input, nodes, log }) {\n  log(\"got\", input);\n  return { count: input.items.length };\n}";

/** Reference text under a folded "how it works" line. */
const REFERENCE = "text-xs text-neutral-400";

/** What a Code block's default export is called with: the signature, each argument (the shared guide) and an example. */
const CodeArgumentsHelp: React.FC = () => (
  <div className={REFERENCE}>
    <CopyChip text={WORKFLOW_CODE_SIGNATURE} label="Copy the function signature" />
    <GuideItems
      className="mt-2.5"
      items={WORKFLOW_CODE_ARGUMENT_NAMES.map((name) => ({ term: name, text: WORKFLOW_CODE_ARGUMENTS[name] }))}
    />
    <p className="mt-3 text-neutral-500">For example</p>
    <pre className="mt-1.5 overflow-x-auto whitespace-pre rounded-md bg-neutral-900/60 px-2.5 py-2 font-mono text-micro leading-4 text-neutral-300">{CODE_EXAMPLE}</pre>
  </div>
);

/** How a Code block runs, what its result becomes and its limits (the shared guide, minus the arguments). */
const CodeRuntimeHelp: React.FC = () => (
  <div className={REFERENCE}>
    <GuideSections sections={blockGuideSections("code", "Runtime", "Result", "Limits")} />
  </div>
);

/** The timeout's default note: the block-wide timeout when that is what applies, else the type's default. */
function timeoutDefaultNote(source: "config" | "node" | "default", nodeMinutes: number | undefined, fallback: string): React.ReactNode {
  return source === "node" && nodeMinutes !== undefined
    ? `${formatMinutes(nodeMinutes)} (this block's timeout, under Run behaviour)`
    : fallback;
}

export const CodeSettings: React.FC = () => {
  const { node } = useInspector();
  const setConfig = useConfigSetter<CodeBlockConfig>();
  const config = node.config as CodeBlockConfig;
  const source = useFieldMessages("config.source");
  const memory = useFieldMessages("config.memoryMb");
  const timeout = useFieldMessages("config.timeoutMinutes");
  const effective = processTimeout(config.timeoutMinutes, node.timeoutMinutes);
  const [larger, setLarger] = useState(false);
  const phone = usePhoneLayout();
  return (
    <>
      <InspectorSection title="JavaScript" anchors={["config.source"]} defaultOpen summary={nodeSummary(node)}>
        <ConfigField
          path="config.source"
          label="Module"
          hint="Its default export runs; what it returns is this block's output."
          aside={phone ? undefined : <OpenLargerButton label="Open the code larger" onClick={() => setLarger(true)} />}
        >
          <CodeBox
            filename="block.mjs"
            title={`${node.name}: code`}
            subtitle="JavaScript module"
            value={config.source}
            onChange={(value) => setConfig({ source: value }, "source")}
            invalid={source.error !== null}
            expanded={larger}
            onExpandedChange={setLarger}
          />
        </ConfigField>
        <div className="space-y-2.5">
          <Disclosure label="What the function receives">
            <CodeArgumentsHelp />
          </Disclosure>
          <Disclosure label="How it runs, and what its result becomes">
            <CodeRuntimeHelp />
          </Disclosure>
        </div>
      </InspectorSection>
      <InspectorSection title="Limits" anchors={["config.memoryMb", "config.timeoutMinutes"]} summary={codeLimitsSummary(config, node.timeoutMinutes)}>
        <ConfigField
          path="config.memoryMb"
          label="Memory"
          hint={`Between ${formatMemoryMb(WORKFLOW_LIMITS.codeMemoryMb.min)} and ${formatMemoryMb(WORKFLOW_LIMITS.codeMemoryMb.max)}${config.memoryMb !== undefined && config.memoryMb >= 1024 ? ` (now ${formatMemoryMb(config.memoryMb)})` : ""}`}
          defaultNote={`${WORKFLOW_LIMITS.codeMemoryMb.default} MB (${formatMemoryMb(WORKFLOW_LIMITS.codeMemoryMb.default)})`}
        >
          <NumberInput
            value={config.memoryMb}
            onValue={(memoryMb) => setConfig({ memoryMb: memoryMb === undefined ? undefined : Math.round(memoryMb) }, "memory")}
            min={WORKFLOW_LIMITS.codeMemoryMb.min}
            max={WORKFLOW_LIMITS.codeMemoryMb.max}
            placeholder={String(WORKFLOW_LIMITS.codeMemoryMb.default)}
            suffix="MB"
            invalid={memory.error !== null}
            className="w-36"
            aria-label="Memory limit"
          />
        </ConfigField>
        <ConfigField
          path="config.timeoutMinutes"
          label="Timeout"
          hint="The block fails if the code runs longer."
          defaultNote={timeoutDefaultNote(effective.source, node.timeoutMinutes, formatMinutes(WORKFLOW_LIMITS.processTimeoutMinutes.default))}
        >
          <DurationInput
            value={config.timeoutMinutes}
            unit="minutes"
            units={["minutes", "hours"]}
            onValue={(timeoutMinutes) => setConfig({ timeoutMinutes }, "timeout")}
            min={1}
            max={WORKFLOW_LIMITS.processTimeoutMinutes.max}
            placeholder={String(WORKFLOW_LIMITS.processTimeoutMinutes.default)}
            invalid={timeout.error !== null}
            ariaLabel="Timeout"
          />
        </ConfigField>
      </InspectorSection>
    </>
  );
};

/** A single-line template value with a secret picker beside it. */
const TemplateValue: React.FC<{ value: string; onChange: (value: string) => void; ariaLabel: string; placeholder?: string; invalid?: boolean }> = ({
  value,
  onChange,
  ariaLabel,
  placeholder,
  invalid
}) => {
  const { scope } = useInspector();
  return (
    <TemplateEditor value={value} onChange={onChange} scope={scope} ariaLabel={ariaLabel} placeholder={placeholder} invalid={invalid} monospace />
  );
};

/** A template value and the Secret menu, side by side; anchored so a problem on the row focuses it. */
const SecretValue: React.FC<{ field: string; value: string; onChange: (value: string) => void; ariaLabel: string; placeholder?: string; invalid?: boolean }> = ({
  field,
  value,
  onChange,
  ariaLabel,
  placeholder,
  invalid
}) => (
  <FieldAnchor field={field} className="flex items-start gap-1">
    <div className="min-w-0 flex-1">
      <TemplateValue value={value} onChange={onChange} ariaLabel={ariaLabel} placeholder={placeholder} invalid={invalid} />
    </div>
    <SecretPicker onPick={(reference) => onChange(value ? `${value}${reference}` : reference)} />
  </FieldAnchor>
);

/** The Commands help: how the script runs and what it outputs (the shared guide). */
const SHELL_HELP = blockGuideSections("shell", "Script", "Result");

const SHELL_TEMPLATE_ERROR = "A script can't contain {{ … }}. Pass the value as an environment variable.";

/**
 * The way out of a script that holds `{{ … }}`: add each value as a variable under Environment in
 * one click, then show what to write in the script instead. The script itself is never rewritten —
 * only its author can tell where a value is read as data — so the error stays until they replace
 * each `{{ … }}`. Nothing to offer on a read-only workflow.
 */
const ShellEnvHelper: React.FC<{ config: ShellBlockConfig; onAdd: () => void }> = ({ config, onAdd }) => {
  const readOnly = useReadOnly();
  if (readOnly) return null;
  const plan = planShellEnvVariables(config.script, config.env);
  const pending = plan.variables.filter((variable) => variable.added).map((variable) => variable.name);
  const incomplete = plan.incomplete ? (
    <p>
      One {"{{ … }}"} in the script isn&apos;t complete: finish it, or remove it from the script.
    </p>
  ) : null;
  if (plan.variables.length === 0) {
    return (
      <Callout tone="info" title="Pass values as environment variables">
        <div className="space-y-1.5">
          <p>
            Add a variable under Environment, such as <code className="font-mono">VALUE</code> with{" "}
            <code className="font-mono">{"{{ input.x }}"}</code>, and read it in the script as <code className="font-mono">&quot;$VALUE&quot;</code>.
          </p>
          {incomplete}
        </div>
      </Callout>
    );
  }
  return (
    <Callout
      tone="info"
      title={pending.length > 0 ? "Pass the values as environment variables" : "Now replace each {{ … }} in the script with the variable shown"}
      action={
        pending.length > 0 ? (
          <Button type="button" size="sm" onClick={onAdd}>
            Add as environment variables
          </Button>
        ) : null
      }
    >
      <div className="space-y-2">
        {pending.length > 0 ? (
          <p>
            Adds <span className="font-mono">{pending.join(", ")}</span> under Environment, each holding its {"{{ … }}"}. The script isn&apos;t
            changed: then replace each {"{{ … }}"} in it with the variable shown.
          </p>
        ) : (
          <p>Each value is under Environment. The script can&apos;t run while it still holds a {"{{ … }}"}.</p>
        )}
        <ul className="space-y-1">
          {plan.variables.map((variable) => (
            <li key={variable.name} className="flex flex-wrap items-center gap-1.5">
              <code className="min-w-0 break-all font-mono text-micro text-neutral-400">{variable.expression}</code>
              <span aria-hidden className="text-neutral-500">
                →
              </span>
              <CopyChip text={`"$${variable.name}"`} label={`Copy "$${variable.name}"`} />
              {variable.added ? <span className="text-neutral-400">new</span> : null}
            </li>
          ))}
        </ul>
        <p className="text-neutral-400">
          Quote it: <code className="font-mono">&quot;$NAME&quot;</code>. Don&apos;t put it inside &apos;…&apos;, eval, sh -c, printf&apos;s first argument,
          or arithmetic: pass it as a separate argument instead.
        </p>
        {incomplete}
      </div>
    </Callout>
  );
};

export const ShellSettings: React.FC = () => {
  const { node, problems } = useInspector();
  const setConfig = useConfigSetter<ShellBlockConfig>();
  const config = node.config as ShellBlockConfig;
  const script = useFieldMessages("config.script");
  const timeout = useFieldMessages("config.timeoutMinutes");
  const templated = hasTemplate(config.script);
  const envRows: KeyValueRow[] = config.env;
  const effective = processTimeout(config.timeoutMinutes, node.timeoutMinutes);
  const [larger, setLarger] = useState(false);
  const phone = usePhoneLayout();
  const named = config.env.map((row) => row.name).filter((name) => name.length > 0);
  return (
    <>
      <InspectorSection
        title="Script"
        anchors={["config.script", "config.shell"]}
        defaultOpen
        summary={`${config.shell} · ${nodeSummary(node)}`}
        aside={
          <FieldAnchor field="config.shell">
            <Segmented
              label="Shell"
              size="sm"
              value={config.shell}
              onChange={(shell) => {
                if (shell !== config.shell) setConfig({ shell }, "shell");
              }}
              options={[
                { id: "bash", label: "bash", title: "Bash (the default)" },
                { id: "sh", label: "sh", title: "POSIX sh, without bash-only features" }
              ]}
              className="w-[104px] shrink-0 coarse:w-[128px]"
            />
          </FieldAnchor>
        }
      >
        <FieldAnchor field="config.script" className="space-y-3">
          <Field
            label="Commands"
            error={templated ? SHELL_TEMPLATE_ERROR : script.error}
            warning={script.warning}
            hint="Runs in the project folder. Exit code 0 means success."
            help={<GuideSections sections={SHELL_HELP} />}
            aside={phone ? undefined : <OpenLargerButton label="Open the script larger" onClick={() => setLarger(true)} />}
          >
            <CodeBox
              filename="script.sh"
              title={`${node.name}: script`}
              subtitle={config.shell}
              value={config.script}
              onChange={(value) => setConfig({ script: value }, "script")}
              height={200}
              invalid={templated || script.error !== null}
              expanded={larger}
              onExpandedChange={setLarger}
            />
          </Field>
          {templated ? (
            <ShellEnvHelper
              config={config}
              onAdd={() =>
                // One undo step; the script is left exactly as written.
                setConfig((current) => {
                  const plan = planShellEnvVariables(current.script, current.env);
                  return plan.variables.some((variable) => variable.added) ? { ...current, env: plan.env } : current;
                }, "add-env")
              }
            />
          ) : null}
        </FieldAnchor>
      </InspectorSection>
      <InspectorSection
        title="Environment"
        anchors={["config.env"]}
        defaultOpen
        help={
          <p>
            Data reaches the script through these variables: {"{{ … }}"} works in their values, never in the script itself.
          </p>
        }
        summary={config.env.length === 0 ? "No variables" : `${config.env.length} ${config.env.length === 1 ? "variable" : "variables"}${named.length > 0 ? ` · ${named.join(", ")}` : ""}`}
      >
        <FieldAnchor field="config.env">
          <KeyValueTable
            rows={envRows}
            onChange={(env) => setConfig({ env }, "env")}
            namePlaceholder="NAME"
            valuePlaceholder="{{ input.text }}"
            addLabel="Add a variable"
            emptyText="Pass data into the script as variables."
            nameInvalid={(name) => (name && !ENV_NAME_PATTERN.test(name) ? "Letters, digits and _, not starting with a digit" : null)}
            rowMessage={(index) => {
              const local = envRowProblem(config.env, index);
              const validation = fieldMessages(problems, `config.env.${index}`);
              return { error: local.error ?? validation.error, warning: local.warning ?? validation.warning };
            }}
            renderValue={(row, index, update) => (
              <SecretValue
                field={`config.env.${index}`}
                value={row.value}
                onChange={update}
                ariaLabel={`Value of ${row.name || `variable ${index + 1}`}`}
                invalid={fieldMessages(problems, `config.env.${index}`).error !== null}
              />
            )}
          />
          {config.env.length > 0 ? (
            <Hint className="mt-2">
              The script reads one as <code className="font-mono text-neutral-400">"$NAME"</code>, quoted.
            </Hint>
          ) : null}
        </FieldAnchor>
      </InspectorSection>
      <InspectorSection title="Limits" anchors={["config.timeoutMinutes"]} summary={shellLimitsSummary(config, node.timeoutMinutes)}>
        <ConfigField
          path="config.timeoutMinutes"
          label="Timeout"
          hint="The block fails if the script runs longer."
          help={<GuideSections sections={blockGuideSections("shell", "Limits")} />}
          defaultNote={timeoutDefaultNote(effective.source, node.timeoutMinutes, formatMinutes(WORKFLOW_LIMITS.processTimeoutMinutes.default))}
        >
          <DurationInput
            value={config.timeoutMinutes}
            unit="minutes"
            units={["minutes", "hours"]}
            onValue={(timeoutMinutes) => setConfig({ timeoutMinutes }, "timeout")}
            min={1}
            max={WORKFLOW_LIMITS.processTimeoutMinutes.max}
            placeholder={String(WORKFLOW_LIMITS.processTimeoutMinutes.default)}
            invalid={timeout.error !== null}
            ariaLabel="Timeout"
          />
        </ConfigField>
      </InspectorSection>
    </>
  );
};

/** "page, limit" / "none": what a collapsed row list holds. */
function rowsSummary(rows: readonly KeyValueRow[]): string {
  if (rows.length === 0) return "none";
  const names = rows.map((row) => row.name).filter((name) => name.length > 0);
  return names.length > 0 ? names.join(", ") : `${rows.length} unnamed`;
}

/** Query parameters or headers: a Disclosure with the count, opened by a problem in it. */
const RequestRows: React.FC<{
  kind: "query" | "header";
  rows: readonly KeyValueRow[];
  onChange: (rows: KeyValueRow[]) => void;
}> = ({ kind, rows, onChange }) => {
  const { problems } = useInspector();
  const field = kind === "query" ? "config.query" : "config.headers";
  const [open, setOpen] = useRevealOpen([field], rows.length > 0);
  const counts = useSectionProblems([field]);
  const what = kind === "query" ? "parameter" : "header";
  return (
    <FieldAnchor field={field}>
      <Disclosure
        label={
          <span className="inline-flex items-center gap-1.5">
            {kind === "query" ? "Query parameters" : "Headers"}
            <ProblemBadge problems={counts} />
          </span>
        }
        summary={rowsSummary(rows)}
        open={open}
        onOpenChange={setOpen}
      >
        <Hint>
          {kind === "header"
            ? "Content-Type comes from the body unless you set it here. The key inserts a secret."
            : "Added to the URL, encoded for you."}
        </Hint>
        <KeyValueTable
          rows={rows}
          onChange={onChange}
          namePlaceholder={kind === "query" ? "Name" : "Header"}
          addLabel={`Add a ${what}`}
          rowMessage={(index) => {
            const local = requestRowProblem(rows, index, kind);
            const validation = fieldMessages(problems, `${field}.${index}`);
            return { error: local.error ?? validation.error, warning: local.warning ?? validation.warning };
          }}
          nameInvalid={(name) => requestRowProblem([{ name, value: "" }], 0, kind).error}
          renderValue={(row, index, update) =>
            kind === "header" ? (
              <SecretValue
                field={`${field}.${index}`}
                value={row.value}
                onChange={update}
                ariaLabel={`Value of ${row.name || `header ${index + 1}`}`}
                invalid={fieldMessages(problems, `${field}.${index}`).error !== null}
              />
            ) : (
              <FieldAnchor field={`${field}.${index}`}>
                <TemplateValue
                  value={row.value}
                  onChange={update}
                  ariaLabel={`Value of ${row.name || `parameter ${index + 1}`}`}
                  invalid={fieldMessages(problems, `${field}.${index}`).error !== null}
                />
              </FieldAnchor>
            )
          }
        />
      </Disclosure>
    </FieldAnchor>
  );
};

/** The HTTP guide's `body` fact (the Request section), for the JSON body's help. */
const HTTP_BODY_GUIDE = guideItemText(blockGuideSection("http", "Request")?.items ?? [], "body");

const JSON_BODY_HELP = (
  <>
    <p>Put a value in as {"{{ … | json }}"} (no quotes around it): the filter writes it as JSON, so text with quotes or line breaks can't break the body.</p>
    {HTTP_BODY_GUIDE !== undefined ? (
      <p>
        <GuideText text={HTTP_BODY_GUIDE} />
      </p>
    ) : null}
    <p>If the filled-in text isn't valid JSON, the block fails without sending.</p>
  </>
);

type BodyKind = HttpBodyKind;

const BODY_OPTIONS: { id: BodyKind; label: string; description: string }[] = [
  { id: "none", label: "None", description: "Nothing is sent." },
  { id: "json", label: "JSON", description: "Sent as application/json." },
  { id: "text", label: "Text", description: "Sent as written, with the content type below." },
  { id: "form", label: "Form", description: "Sent URL-encoded, like an HTML form." }
];

/** The success-status list, typed freely: shows what was typed while it still stands for the stored list, else the stored list (undo, redo). */
const StatusList: React.FC<{ config: HttpBlockConfig; onStatuses: (statuses: number[]) => void }> = ({ config, onStatuses }) => {
  const stored = config.successStatuses === "2xx" ? "2xx" : statusListText(config.successStatuses);
  const [draft, setDraft] = useState<{ text: string; basis: string } | null>(null);
  const text = draft !== null && draft.basis === stored ? draft.text : stored === "2xx" ? "" : stored;
  const problem = statusListProblem(text);
  return (
    <Field label="Statuses" error={problem} hint="Separate them with commas.">
      <TextInput
        value={text}
        placeholder="200, 201, 404"
        invalid={problem !== null}
        inputMode="numeric"
        onValue={(next) => {
          const { statuses } = parseStatusList(next);
          let basis = stored;
          if (statuses.length > 0 && statusListText(statuses) !== stored) {
            onStatuses(statuses);
            basis = statusListText(statuses);
          }
          setDraft({ text: next, basis });
        }}
      />
    </Field>
  );
};

export const HttpSettings: React.FC = () => {
  const { node, scope, problems } = useInspector();
  const setConfig = useConfigSetter<HttpBlockConfig>();
  const config = node.config as HttpBlockConfig;
  const url = useFieldMessages("config.url");
  const bodyValue = useFieldMessages("config.body.value");
  const timeout = useFieldMessages("config.timeoutSeconds");
  const statuses = useFieldMessages("config.successStatuses");
  const methodId = useId();
  // The latest explicit list, so switching to "Any 2xx" and back restores it.
  const lastList = useRef<number[]>([200]);
  if (config.successStatuses !== "2xx" && config.successStatuses.length > 0) lastList.current = config.successStatuses;
  const bodyKind: BodyKind = config.body?.kind ?? "none";
  const sends = methodSendsBody(config.method);
  const effectiveTimeout = httpTimeout(config.timeoutSeconds, node.timeoutMinutes);
  const jsonProblem = config.body?.kind === "json" && bodyValue.error === null ? jsonBodyProblem(config.body.value) : null;
  const httpNode = node as Extract<typeof node, { type: "http" }>;
  return (
    <>
      <InspectorSection
        title="Request"
        anchors={["config.method", "config.url", "config.query", "config.headers"]}
        defaultOpen
        summary={httpRequestSummary(httpNode)}
      >
        <ConfigField
          path="config.url"
          label="URL"
          help={<GuideItems items={(blockGuideSection("http", "Request")?.items ?? []).filter((item) => item.term !== "body")} />}
        >
          {/* The URL drops under the method when the panel is too narrow for both. */}
          <div className="flex flex-wrap items-start gap-1.5">
            <FieldAnchor field="config.method" className="w-[92px] shrink-0 [.wf-touch_&]:w-[112px]">
              <SelectInput
                id={methodId}
                value={config.method}
                aria-label="Method"
                onValue={(method) => setConfig({ method: method as HttpBlockConfig["method"] }, "method")}
              >
                {HTTP_METHODS.map((method) => (
                  <option key={method} value={method}>
                    {method}
                  </option>
                ))}
              </SelectInput>
            </FieldAnchor>
            <div className="flex min-w-[11rem] flex-1 items-start gap-1">
              <div className="min-w-0 flex-1">
                <TemplateEditor
                  value={config.url}
                  onChange={(value) => setConfig({ url: value }, "url")}
                  scope={scope}
                  placeholder="https://api.example.com/items"
                  ariaLabel="URL"
                  monospace
                  invalid={url.error !== null}
                />
              </div>
              <SecretPicker onPick={(reference) => setConfig({ url: `${config.url}${reference}` }, "url")} />
            </div>
          </div>
        </ConfigField>
        <div className="space-y-2.5">
          <RequestRows kind="query" rows={config.query} onChange={(query) => setConfig({ query }, "query")} />
          <RequestRows kind="header" rows={config.headers} onChange={(headers) => setConfig({ headers }, "headers")} />
        </div>
      </InspectorSection>
      <InspectorSection title="Body" anchors={["config.body"]} defaultOpen={sends} summary={httpBodySummary(config)}>
        {sends ? null : config.body ? (
          <Callout tone="warn">
            {config.method} requests send no body, so this one is ignored. Switch the method to POST, PUT, PATCH or DELETE to send it.
          </Callout>
        ) : (
          <Hint>{config.method} requests send no body. POST, PUT, PATCH and DELETE do.</Hint>
        )}
        <FieldAnchor field="config.body" className="space-y-3">
          <Segmented
            label="Body"
            value={bodyKind}
            onChange={(kind) => {
              // Picking the kind already chosen changes nothing (it must not empty a form or drop a content type).
              if (kind !== bodyKind) setConfig((current) => httpConfigWithBodyKind(current, kind), "body-kind");
            }}
            options={BODY_OPTIONS}
          />
          {config.body?.kind === "json" || config.body?.kind === "text" ? (
            <FieldAnchor field="config.body.value">
              <Field
                label={config.body.kind === "json" ? "JSON" : "Text"}
                help={config.body.kind === "json" ? JSON_BODY_HELP : undefined}
                error={bodyValue.error}
                warning={bodyValue.warning ?? jsonProblem}
                hint={config.body.kind === "json" ? "Write values as {{ … | json }}." : undefined}
              >
                <TemplateEditor
                  value={config.body.value}
                  onChange={(value) => setConfig((current) => ({ ...current, body: { ...(current.body as { kind: "json" | "text"; value: string }), value } }) as HttpBlockConfig, "body")}
                  scope={scope}
                  multiline
                  monospace
                  minHeight={120}
                  ariaLabel="Request body"
                  invalid={bodyValue.error !== null}
                  placeholder={config.body.kind === "json" ? '{ "text": {{ nodes.Review.output.text | json }} }' : ""}
                />
              </Field>
            </FieldAnchor>
          ) : null}
          {config.body?.kind === "text" ? (
            <Field label="Content type" optional defaultNote="text/plain; charset=utf-8" hint="A Content-Type header wins over this">
              <TextInput
                value={config.body.contentType ?? ""}
                placeholder="text/plain"
                onValue={(contentType) =>
                  setConfig((current) => {
                    const { contentType: _previous, ...body } = current.body as { kind: "text"; value: string; contentType?: string };
                    return { ...current, body: contentType ? { ...body, contentType } : body } as HttpBlockConfig;
                  }, "content-type")
                }
              />
            </Field>
          ) : null}
          {config.body?.kind === "form" ? (
            <FieldAnchor field="config.body.fields">
              <Field label="Fields">
                <KeyValueTable
                  rows={config.body.fields}
                  onChange={(fields) =>
                    setConfig((current) => ({ ...current, body: { ...(current.body as { kind: "form"; fields: KeyValueRow[] }), fields } }) as HttpBlockConfig, "form")
                  }
                  addLabel="Add a field"
                  emptyText="No fields yet."
                  rowMessage={(index) => {
                    const fields = (config.body as { fields: KeyValueRow[] }).fields;
                    const local = requestRowProblem(fields, index, "query");
                    const validation = fieldMessages(problems, `config.body.fields.${index}`);
                    return { error: local.error ?? validation.error, warning: local.warning ?? validation.warning };
                  }}
                  renderValue={(row, index, update) => (
                    <FieldAnchor field={`config.body.fields.${index}`}>
                      <TemplateValue
                        value={row.value}
                        onChange={update}
                        ariaLabel={`Value of ${row.name || `field ${index + 1}`}`}
                        invalid={fieldMessages(problems, `config.body.fields.${index}`).error !== null}
                      />
                    </FieldAnchor>
                  )}
                />
              </Field>
            </FieldAnchor>
          ) : null}
        </FieldAnchor>
      </InspectorSection>
      <InspectorSection
        title="Response"
        anchors={["config.successStatuses", "config.followRedirects", "config.timeoutSeconds"]}
        summary={httpResponseSummary(config, node.timeoutMinutes)}
      >
        <FieldAnchor field="config.successStatuses" className="space-y-3">
          <Field
            label="Succeeds on"
            error={statuses.error}
            warning={statuses.warning}
            hint="Any other status fails the block; its failure output still carries the response."
            help={<GuideSections sections={blockGuideSections("http", "Response")} />}
          >
            <Segmented
              label="Success statuses"
              size="sm"
              value={config.successStatuses === "2xx" ? "2xx" : "list"}
              onChange={(kind) => {
                // Picking the option already chosen changes nothing (it must not reset an edited list).
                const next = successStatusesForMode(config.successStatuses, kind, lastList.current);
                if (next !== config.successStatuses) setConfig({ successStatuses: next }, "statuses");
              }}
              options={[
                { id: "2xx", label: "Any 2xx" },
                { id: "list", label: "Only these" }
              ]}
            />
          </Field>
          {config.successStatuses !== "2xx" ? <StatusList config={config} onStatuses={(statuses) => setConfig({ successStatuses: statuses }, "statuses")} /> : null}
        </FieldAnchor>
        <FieldAnchor field="config.followRedirects">
          <ToggleRow
            checked={config.followRedirects}
            onChange={(followRedirects) => setConfig({ followRedirects }, "redirects")}
            label="Follow redirects"
            description={
              config.followRedirects
                ? "The final answer is the response."
                : "A redirect (3xx) is the answer, and fails the block unless its status is listed above."
            }
          />
        </FieldAnchor>
        <ConfigField
          path="config.timeoutSeconds"
          label="Timeout"
          hint="The block fails if the answer takes longer."
          help={<GuideSections sections={blockGuideSections("http", "Limits")} />}
          defaultNote={
            effectiveTimeout.source === "node" && node.timeoutMinutes !== undefined
              ? `${formatSeconds(effectiveTimeout.seconds)} (this block's timeout, under Run behaviour)`
              : formatSeconds(WORKFLOW_LIMITS.httpTimeoutSeconds.default)
          }
        >
          <DurationInput
            value={config.timeoutSeconds}
            unit="seconds"
            units={["seconds", "minutes"]}
            onValue={(timeoutSeconds) => setConfig({ timeoutSeconds }, "timeout")}
            min={1}
            max={WORKFLOW_LIMITS.httpTimeoutSeconds.max}
            placeholder={String(WORKFLOW_LIMITS.httpTimeoutSeconds.default)}
            invalid={timeout.error !== null}
            ariaLabel="Timeout"
          />
        </ConfigField>
      </InspectorSection>
    </>
  );
};
