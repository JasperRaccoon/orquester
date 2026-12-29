/**
 * The MCP server editor: name, transport, the
 * command and its arguments (a pasted command line is split into them), or
 * the URL; env and headers as key/value rows whose values on disk show only
 * as "Value set" with Replace and Remove; and an Advanced disclosure of the
 * agent's own extra fields. The rules are `mcp.logic.ts`.
 */

import React, { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { KeyRound, Plus } from "lucide-react";

import type { BoxMcpRunInBoxResponse, ProfileItemDetail } from "@orquester/api";

import type { ApiClient } from "../../../../lib/api-client";
import { useBoxesEnabled } from "../../../../lib/boxes/hooks";
import { runsInBox, sanitizeBoxMcpRunInBoxResponse } from "../../../../lib/boxes/validate";
import { profileError } from "./errors";
import { useEditorEnv, useEditorWide, useReportDirty, useTouch } from "./env";
import { EditorShell } from "./EditorShell";
import {
  Disclosure,
  Field,
  FieldError,
  Hint,
  IconAction,
  RemoveIcon,
  SectionHeading,
  Segmented,
  SmallButton,
  SpecInput,
  SwitchRow,
  TextInput,
  describedBy
} from "./fields";
import { kindTitle } from "./layout.logic";
import {
  argRows,
  hasAdvancedValues,
  initialMcpForm,
  mcpAdvancedFields,
  mcpDraftFromForm,
  mcpFormOrigin,
  mcpFormSignature,
  mcpTransports,
  newSecretRow,
  parsePastedCommandLine,
  saveGlobalRunInBox,
  validateMcpForm,
  type ArgRow,
  type McpForm,
  type McpValidation,
  type SecretRow,
  type SecretRowsKind
} from "./mcp.logic";
import { SubmitStatus, useProfileSubmit } from "./use-submit";

type McpDetail = Extract<ProfileItemDetail, { kind: "mcp" }>;

const TRANSPORT_LABELS: Record<string, string> = { stdio: "Command (stdio)", http: "HTTP", sse: "SSE" };
const TRANSPORT_SHORT: Record<string, string> = { stdio: "stdio", http: "HTTP", sse: "SSE" };

export const McpEditor: React.FC<{ detail?: McpDetail; onReload?: () => void }> = ({ detail, onReload }) => {
  const env = useEditorEnv();
  const { agent, api } = env;
  const origin = useMemo(() => mcpFormOrigin(detail?.mcp), [detail]);
  const [initial] = useState(() => initialMcpForm(agent, detail?.mcp));
  const [form, setForm] = useState<McpForm>(initial);
  const [showErrors, setShowErrors] = useState(false);
  const submit = useProfileSubmit();
  const validation = validateMcpForm(agent, form);
  // boxes: the Global "Run in box" switch lives in the daemon's box-mcp.json, not in the agent's files.
  const boxesOn = useBoxesEnabled();
  const runInBox = useGlobalRunInBox(api, boxesOn);
  const savedName = detail?.mcp.name ?? null;
  const runInBoxInitial = runInBox.settings !== null && savedName !== null && runsInBox(runInBox.settings, agent, savedName);
  const [runInBoxChoice, setRunInBoxChoice] = useState<boolean | null>(null);
  const runInBoxChecked = runInBoxChoice ?? runInBoxInitial;
  useReportDirty(mcpFormSignature(form) !== mcpFormSignature(initial) || runInBoxChecked !== runInBoxInitial);

  const change = useCallback(
    (patch: Partial<McpForm>) => {
      setForm((current) => ({ ...current, ...patch }));
      submit.clear();
    },
    [submit]
  );

  const save = () => {
    if (!validation.valid) {
      setShowErrors(true);
      return;
    }
    const mcp = mcpDraftFromForm(agent, form, origin, { nullCleared: true });
    // Only a switch that was read and shown is written.
    const settings = boxesOn ? runInBox.settings : null;
    void submit.run(async (onConflict) => {
      const response = detail
        ? await api.updateAgentProfileItem(agent, detail.item.id, { revision: detail.item.revision, draft: { kind: "mcp", mcp } })
        : await api.createAgentProfileItem(agent, { draft: { kind: "mcp", mcp }, onConflict });
      if (settings === null) return response;
      return saveGlobalRunInBox(api, agent, response, { settings, previousName: savedName, name: mcp.name, wanted: runInBoxChecked });
    });
  };

  return (
    <EditorShell
      title={kindTitle(detail ? "edit" : "create", "mcp")}
      status={
        <SubmitStatus state={submit} onResolveConflict={detail ? undefined : submit.resolveConflict} onDismiss={submit.clear} onReload={onReload} nameShown />
      }
      primary={{ label: detail ? "Save" : "Add server", busy: submit.busy, onClick: save }}
    >
      <McpFormView
        mode={detail ? "edit" : "create"}
        form={form}
        onChange={change}
        validation={validation}
        showErrors={showErrors}
        nameError={submit.nameError}
        runInBox={
          boxesOn
            ? {
                checked: runInBoxChecked,
                onChange: (checked) => {
                  setRunInBoxChoice(checked);
                  submit.clear();
                },
                disabled: runInBox.settings === null,
                note: runInBox.error ?? (runInBox.settings === null ? "Reading the setting…" : undefined)
              }
            : undefined
        }
      />
    </EditorShell>
  );
};

/** boxes: every Global server's "Run in box" setting, read once while the plugin is on. */
function useGlobalRunInBox(api: ApiClient, enabled: boolean): { settings: BoxMcpRunInBoxResponse | null; error: string | null } {
  const [state, setState] = useState<{ settings: BoxMcpRunInBoxResponse | null; error: string | null }>({ settings: null, error: null });
  const loadedRef = useRef<string | null>(null);
  useEffect(() => {
    // The client is replaced on every reconnect: settings that were read stay, or a save would skip the switch.
    if (enabled && loadedRef.current === api.connection.id) return undefined;
    loadedRef.current = null;
    if (!enabled) return undefined;
    const controller = new AbortController();
    setState({ settings: null, error: null });
    api
      .getBoxMcpRunInBox(controller.signal)
      .then((raw: unknown) => {
        if (controller.signal.aborted) return;
        const settings = sanitizeBoxMcpRunInBoxResponse(raw);
        if (settings) loadedRef.current = api.connection.id;
        setState(settings ? { settings, error: null } : { settings: null, error: "Couldn't read this setting: the daemon answered in an unexpected shape." });
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted) setState({ settings: null, error: `Couldn't read this setting: ${profileError(error).message}` });
      });
    return () => controller.abort();
  }, [api, enabled]);
  return state;
}

interface McpFormViewProps {
  mode: "create" | "edit";
  form: McpForm;
  onChange: (patch: Partial<McpForm>) => void;
  validation: McpValidation;
  /** Show every problem (after a Save), not just those in fields already typed in. */
  showErrors: boolean;
  /** The daemon refused the name. */
  nameError?: string;
  /** boxes: the "Run in box" switch, shown only while the Ephemeral AI VMs plugin is on. */
  runInBox?: RunInBoxSwitch;
}

/** boxes: what the MCP form's "Run in box" switch shows and does. */
export interface RunInBoxSwitch {
  checked: boolean;
  onChange: (checked: boolean) => void;
  /** Still reading the setting, or it could not be read. */
  disabled?: boolean;
  /** Why it is disabled, under the switch. */
  note?: string;
}

/** boxes: the switch's help text. */
export const RUN_IN_BOX_HELP = "Runs this server inside the VM for box chats; its secrets will be present in the VM while it runs.";

export const McpFormView: React.FC<McpFormViewProps> = ({
  mode,
  form,
  onChange,
  validation,
  showErrors,
  nameError,
  runInBox
}) => {
  const { agent } = useEditorEnv();
  const touch = useTouch();
  const ids = useId();
  const errors = validation.errors;
  const shown = (error: string | undefined, typed: string) => (showErrors || typed.trim() !== "" ? error : undefined);
  const nameMessage = nameError ?? shown(errors.name, form.name);
  const transports = mcpTransports(agent);
  const advancedFields = mcpAdvancedFields(agent);
  const [advanced, setAdvanced] = useState(() => hasAdvancedValues(agent, form));

  const onCommandPaste = (event: React.ClipboardEvent<HTMLInputElement>) => {
    const parsed = parsePastedCommandLine(event.clipboardData.getData("text"));
    if (!parsed) return;
    event.preventDefault();
    onChange({
      command: parsed.command,
      args: argRows(parsed.args),
      env: [...form.env, ...parsed.env.map((entry) => newSecretRow(entry.key, entry.value))]
    });
  };

  return (
    <>
      <Field
        id={`${ids}-name`}
        label="Name"
        required
        error={nameMessage}
        hint={mode === "edit" ? undefined : "Agents see its tools as mcp__name__tool."}
      >
        <TextInput
          id={`${ids}-name`}
          mono
          value={form.name}
          placeholder="jira-cloud"
          autoFocus={!touch && mode === "create"}
          invalid={Boolean(nameMessage)}
          aria-required
          aria-describedby={describedBy(`${ids}-name`, nameMessage, mode === "create")}
          onChange={(event) => onChange({ name: event.target.value })}
        />
      </Field>

      {transports.length > 1 ? (
        <div className="space-y-1.5">
          <div aria-hidden className="text-xs font-medium text-neutral-300">
            How it connects
          </div>
          <Segmented
            label="Transport"
            options={transports.map((transport) => ({
              value: transport,
              label: TRANSPORT_LABELS[transport] ?? transport,
              shortLabel: TRANSPORT_SHORT[transport]
            }))}
            value={form.transport}
            onChange={(transport) => onChange({ transport })}
          />
        </div>
      ) : null}

      {form.transport === "stdio" ? (
        <>
          <Field
            id={`${ids}-command`}
            label="Command"
            required
            error={shown(errors.command, form.command)}
            hint="Paste a whole command line here: it is split for you."
          >
            <TextInput
              id={`${ids}-command`}
              mono
              value={form.command}
              placeholder="npx"
              invalid={Boolean(shown(errors.command, form.command))}
              aria-required
              aria-describedby={describedBy(`${ids}-command`, shown(errors.command, form.command), true)}
              onPaste={onCommandPaste}
              onChange={(event) => onChange({ command: event.target.value })}
            />
          </Field>
          <ArgsEditor idPrefix={`${ids}-arg`} args={form.args} onChange={(args) => onChange({ args })} />
          <Field id={`${ids}-cwd`} label="Working directory" optional>
            <TextInput
              id={`${ids}-cwd`}
              mono
              value={form.cwd}
              placeholder="/path/the/server/runs/in"
              onChange={(event) => onChange({ cwd: event.target.value })}
            />
          </Field>
          <SecretRowsEditor
            kind="env"
            idPrefix={`${ids}-env`}
            rows={form.env}
            errors={errors.env}
            showErrors={showErrors}
            onChange={(rows) => onChange({ env: rows })}
          />
        </>
      ) : (
        <>
          <Field id={`${ids}-url`} label="URL" required error={shown(errors.url, form.url)}>
            <TextInput
              id={`${ids}-url`}
              mono
              type="url"
              inputMode="url"
              value={form.url}
              placeholder="https://mcp.example.com/mcp"
              invalid={Boolean(shown(errors.url, form.url))}
              aria-required
              aria-describedby={describedBy(`${ids}-url`, shown(errors.url, form.url))}
              onChange={(event) => onChange({ url: event.target.value })}
            />
          </Field>
          <SecretRowsEditor
            kind="headers"
            idPrefix={`${ids}-header`}
            rows={form.headers}
            errors={errors.headers}
            showErrors={showErrors}
            onChange={(rows) => onChange({ headers: rows })}
          />
        </>
      )}

      {runInBox ? (
        <div data-mcp-run-in-box>
          <SwitchRow
            id={`${ids}-run-in-box`}
            label="Run in box"
            help={RUN_IN_BOX_HELP}
            checked={runInBox.checked}
            disabled={runInBox.disabled}
            onChange={runInBox.onChange}
          />
          {runInBox.note ? <Hint className="mt-1">{runInBox.note}</Hint> : null}
        </div>
      ) : null}

      {advancedFields.length > 0 ? (
        <Disclosure
          label="Advanced"
          summary={advancedFields.map((spec) => spec.label.replace(/ \(.*\)$/, "")).join(", ")}
          open={advanced}
          onToggle={() => setAdvanced((open) => !open)}
        >
          <div className="space-y-4">
            {advancedFields.map((spec) => (
              <SpecInput
                key={spec.key}
                id={`${ids}-adv-${spec.key}`}
                spec={spec}
                value={form.advanced[spec.key] ?? (spec.type === "boolean" ? false : "")}
                error={errors.advanced[spec.key]}
                onChange={(value) => onChange({ advanced: { ...form.advanced, [spec.key]: value } })}
              />
            ))}
          </div>
        </Disclosure>
      ) : null}
    </>
  );
};

const ArgsEditor: React.FC<{ idPrefix: string; args: ArgRow[]; onChange: (args: ArgRow[]) => void }> = ({
  idPrefix,
  args,
  onChange
}) => (
  <div className="space-y-1.5">
    <SectionHeading
      aside={
        <SmallButton tone="ghost" className="-mr-2" onClick={() => onChange([...args, { value: "", emptyKept: false }])}>
          <Plus size={13} aria-hidden /> Add argument
        </SmallButton>
      }
    >
      Arguments
    </SectionHeading>
    <ol className="space-y-1.5 empty:hidden">
      {args.map((arg, index) => (
        <li key={index} className="flex min-w-0 items-center gap-1.5">
          <span aria-hidden className="w-4 shrink-0 text-right text-micro tabular-nums text-neutral-500">
            {index + 1}
          </span>
          <TextInput
            id={`${idPrefix}-${index}`}
            mono
            aria-label={`Argument ${index + 1}`}
            value={arg.value}
            placeholder={arg.emptyKept ? "(empty)" : undefined}
            onChange={(event) => onChange(args.map((entry, at) => (at === index ? { ...entry, value: event.target.value } : entry)))}
          />
          <IconAction label={`Remove argument ${index + 1}`} tone="danger" onClick={() => onChange(args.filter((_, at) => at !== index))}>
            <RemoveIcon />
          </IconAction>
        </li>
      ))}
    </ol>
  </div>
);

const SECRET_COPY: Record<SecretRowsKind, { heading: string; add: string; keyLabel: string; keyPlaceholder: string }> = {
  env: {
    heading: "Environment",
    add: "Add variable",
    keyLabel: "Variable name",
    keyPlaceholder: "API_KEY"
  },
  headers: {
    heading: "Headers",
    add: "Add header",
    keyLabel: "Header name",
    keyPlaceholder: "Authorization"
  }
};

/**
 * Key/value rows. A value on disk is never shown or prefilled: its row says
 * "Value set" and offers Replace (an empty input for the new value) and Remove.
 * One whose value is gone shows the empty input at once.
 * Side by side when the editor is wide, stacked when narrow.
 */
const SecretRowsEditor: React.FC<{
  kind: SecretRowsKind;
  idPrefix: string;
  rows: SecretRow[];
  errors: Record<string, string>;
  showErrors: boolean;
  onChange: (rows: SecretRow[]) => void;
}> = ({ kind, idPrefix, rows, errors, showErrors, onChange }) => {
  const wide = useEditorWide();
  const copy = SECRET_COPY[kind];
  const update = (id: string, patch: Partial<SecretRow>) =>
    onChange(rows.map((row) => (row.id === id ? { ...row, ...patch } : row)));
  const remove = (id: string) => onChange(rows.filter((row) => row.id !== id));

  return (
    <div className="space-y-1.5">
      <SectionHeading
        aside={
          <SmallButton tone="ghost" className="-mr-2" onClick={() => onChange([...rows, newSecretRow()])}>
            <Plus size={13} aria-hidden /> {copy.add}
          </SmallButton>
        }
      >
        {copy.heading}
      </SectionHeading>
      <ul className={wide ? "space-y-1.5 empty:hidden" : "space-y-4 empty:hidden"}>
        {rows.map((row) => {
          const rowId = `${idPrefix}-${row.id}`;
          const error = row.state === "new" && !showErrors && row.key.trim() === "" ? undefined : errors[row.id];
          const keyCell =
            row.state === "new" ? (
              <TextInput
                id={`${rowId}-key`}
                mono
                aria-label={copy.keyLabel}
                placeholder={copy.keyPlaceholder}
                value={row.key}
                invalid={Boolean(error)}
                onChange={(event) => update(row.id, { key: event.target.value })}
              />
            ) : (
              <span className="block min-w-0 truncate font-mono text-ui text-neutral-100" title={row.key}>
                {row.key}
              </span>
            );
          const valueCell =
            row.state === "existing" ? (
              <span className="inline-flex items-center gap-1.5 text-xs text-neutral-400" title="The value is on the server and is never shown">
                <KeyRound size={12} aria-hidden className="text-neutral-500" />
                Value set
              </span>
            ) : (
              <TextInput
                id={`${rowId}-value`}
                mono
                autoComplete="off"
                autoFocus={row.state === "replace"}
                aria-label={row.state !== "new" ? `New value for ${row.key}` : `Value for ${row.key.trim() || copy.keyLabel.toLowerCase()}`}
                placeholder={row.state === "missing" ? "Value missing" : row.state === "replace" ? "New value" : "Value"}
                value={row.value}
                invalid={Boolean(error) && row.state !== "new"}
                onChange={(event) => update(row.id, { value: event.target.value })}
              />
            );
          const actions = (
            <div className="flex shrink-0 items-center gap-1">
              {row.state === "existing" ? (
                <SmallButton tone="ghost" aria-label={`Replace ${row.key}`} onClick={() => update(row.id, { state: "replace", value: "" })}>
                  Replace
                </SmallButton>
              ) : null}
              {row.state === "replace" ? (
                <SmallButton tone="ghost" aria-label={`Keep the current value of ${row.key}`} onClick={() => update(row.id, { state: "existing", value: "" })}>
                  Keep
                </SmallButton>
              ) : null}
              <IconAction label={`Remove ${row.key.trim() || "this row"}`} tone="danger" onClick={() => remove(row.id)}>
                <RemoveIcon />
              </IconAction>
            </div>
          );
          return (
            <li key={row.id} data-secret-row={row.state} className="min-w-0">
              {wide ? (
                <div className="grid min-w-0 grid-cols-[minmax(0,2fr)_minmax(0,3fr)_auto] items-center gap-2 coarse:min-h-10">
                  <div className="min-w-0">{keyCell}</div>
                  <div className="min-w-0">{valueCell}</div>
                  {actions}
                </div>
              ) : (
                <div className="min-w-0 space-y-1.5">
                  <div className="flex min-w-0 items-center gap-2">
                    <div className="min-w-0 flex-1">{keyCell}</div>
                    {actions}
                  </div>
                  <div className="min-w-0">{valueCell}</div>
                </div>
              )}
              {error ? (
                <div className="mt-1.5">
                  <FieldError>{error}</FieldError>
                </div>
              ) : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
};
