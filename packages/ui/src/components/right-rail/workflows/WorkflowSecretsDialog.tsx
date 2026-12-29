/**
 * Workflow secrets: the NAMES this daemon holds — global, or one workflow's
 * own (which shadow a global one of the same name) — with set / replace and
 * delete. Values are write-only: typed here, sent once, never read back.
 * A value under 4 characters is not redacted from logs, so the
 * form and the list both warn about it.
 */

import React, { useEffect, useId, useMemo, useState } from "react";
import { AlertTriangle, Eye, EyeOff, Loader2, Pencil, Trash2 } from "lucide-react";

import type { WorkflowSecretName, WorkflowSummary } from "@orquester/api";

import { useApi } from "../../../context/orquester-context";
import { useTouchLayout } from "../../../hooks/use-media-query";
import { cn } from "../../../lib/cn";
import { KEYBOARD_SURFACE_PROPS } from "../../../lib/keyboard-surfaces";
import { relativeTime } from "../../../lib/relative-time";
import { useWorkflowSecrets } from "../../../lib/workflows/hooks";
import { isValidSecretName, normalizeSecretName } from "../../../lib/workflows/new-workflow";
import { deleteWorkflowSecret, setWorkflowSecret } from "../../../lib/workflows/store";
import { Button } from "../../ui/button";
import { IconButton } from "../../ui/icon-button";
import { Input } from "../../ui/input";
import { Modal } from "../../ui/modal";
import { SkeletonRows } from "../../ui/skeleton";
import { Field } from "../form";
import { RailChip, RailNotice, RailSectionLabel, RailSegmented } from "../primitives";
import { DialogHeader, SelectField } from "./dialog-parts";

/** Values under this many characters are not redacted. */
export const SHORT_SECRET_CHARS = 4;
const MAX_VALUE_BYTES = 64 * 1024;

export interface WorkflowSecretsDialogProps {
  /** Workflows a secret can belong to; `initialWorkflowId`, else the first, is preselected. */
  workflows: readonly WorkflowSummary[];
  initialWorkflowId?: string | null;
  onClose: () => void;
}

type Scope = "global" | "workflow";

export const WorkflowSecretsDialog: React.FC<WorkflowSecretsDialogProps> = ({
  workflows,
  initialWorkflowId,
  onClose
}) => {
  const api = useApi();
  const ids = useId();
  const touch = useTouchLayout();
  const [scope, setScope] = useState<Scope>(initialWorkflowId ? "workflow" : "global");
  const [pickedId, setPickedId] = useState<string | null>(initialWorkflowId ?? null);
  // What the select shows: a pick that is not in the list (which can load or shrink while this is open) reads as the first.
  const workflowId = workflows.length === 0 || workflows.some((w) => w.id === pickedId) ? pickedId : workflows[0].id;
  const scopedId = scope === "workflow" ? workflowId : null;
  const view = useWorkflowSecrets(scopedId);

  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const [reveal, setReveal] = useState(false);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [rowError, setRowError] = useState<string | null>(null);
  // A delete being confirmed, or its error, belongs to the list it was started in.
  useEffect(() => {
    setConfirming(null);
    setRowError(null);
  }, [scopedId]);

  // A workflow's list holds the globals too; this dialog shows the scope it is on.
  const listed = useMemo(
    () => view.secrets.filter((secret) => (scopedId ? secret.scope === "workflow" : secret.scope === "global")),
    [view.secrets, scopedId]
  );
  const shadowed = useMemo(() => {
    if (!scopedId) return new Set<string>();
    return new Set(view.secrets.filter((s) => s.scope === "global").map((s) => s.name));
  }, [view.secrets, scopedId]);

  const nameValid = isValidSecretName(name);
  const short = value.length > 0 && value.length < SHORT_SECRET_CHARS;
  const tooLong = new TextEncoder().encode(value).length > MAX_VALUE_BYTES;
  const replacing = listed.some((secret) => secret.name === name);
  const canSave = nameValid && value.length > 0 && !tooLong && !saving && (scope === "global" || workflowId !== null);

  const save = async () => {
    if (!canSave) return;
    setSaving(true);
    setFormError(null);
    const result = await setWorkflowSecret(api, name, value, scopedId);
    setSaving(false);
    if (result.ok) {
      setName("");
      setValue("");
      setReveal(false);
    } else {
      setFormError(result.error);
    }
  };

  const remove = async (secret: WorkflowSecretName) => {
    setRowError(null);
    const result = await deleteWorkflowSecret(api, secret.name, scopedId);
    setConfirming(null);
    if (!result.ok) setRowError(`Couldn't delete ${secret.name}: ${result.error}`);
  };

  const scopeTitle = scopedId ? (workflows.find((w) => w.id === scopedId)?.name ?? "This workflow") : "Global";

  return (
    <Modal open onClose={onClose} className="max-h-[calc(100dvh-1.5rem)] max-w-lg sm:max-h-[90vh]">
      <div {...KEYBOARD_SURFACE_PROPS} className="flex min-h-0 w-full flex-col">
        <DialogHeader
          title="Workflow secrets"
          subtitle="Blocks read them as {{secrets.NAME}}. A value is never shown again."
          onClose={onClose}
        />
        <div className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 pb-5 pt-1">
          <div className="space-y-2">
            <RailSegmented
              label="Which secrets"
              options={[
                { id: "global", label: "Global", title: "Every workflow can read these" },
                {
                  id: "workflow",
                  label: "One workflow",
                  title: workflows.length ? "Only this workflow; it wins over a global of the same name" : "No workflows yet",
                  disabled: workflows.length === 0
                }
              ]}
              value={scope}
              onChange={(next) => {
                setScope(next);
                setPickedId(workflowId);
              }}
            />
            {scope === "workflow" ? (
              <SelectField
                aria-label="Workflow"
                touch={touch}
                value={workflowId ?? ""}
                onChange={(event) => setPickedId(event.target.value)}
              >
                {workflows.map((workflow) => (
                  <option key={workflow.id} value={workflow.id}>
                    {workflow.name}
                  </option>
                ))}
              </SelectField>
            ) : null}
          </div>

          <section aria-label={`${scopeTitle} secrets`} className="space-y-1.5">
            {listed.length === 0 ? (
              view.status === "loading" ? (
                <SkeletonRows rows={2} label="Loading the secrets" />
              ) : view.status === "error" ? (
                <RailNotice>{view.error}</RailNotice>
              ) : (
                <p className="text-ui text-neutral-400">None yet. Add the first below.</p>
              )
            ) : (
              <ul className="-mx-2">
                {listed.map((secret) => (
                  <li key={secret.name} className="flex min-w-0 items-center gap-2 rounded-lg px-2.5 py-1.5 transition-colors duration-150 can-hover:hover:bg-neutral-800/40">
                    <div className="min-w-0 flex-1">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <span title={secret.name} className="truncate font-mono text-ui text-neutral-100">
                          {secret.name}
                        </span>
                        {secret.short ? (
                          <span title="Under 4 characters: not redacted from logs" className="shrink-0 text-warn">
                            <AlertTriangle size={12} aria-hidden />
                            <span className="sr-only">(short value, not redacted)</span>
                          </span>
                        ) : null}
                        {shadowed.has(secret.name) ? (
                          <RailChip title="Shadows the global secret of the same name">shadows global</RailChip>
                        ) : null}
                      </div>
                      {secret.updatedAt ? (
                        <div className="text-xs text-neutral-500">
                          Updated {relativeTime(secret.updatedAt) || "—"}
                        </div>
                      ) : null}
                    </div>
                    {confirming === secret.name ? (
                      <div role="group" aria-label={`Delete ${secret.name}?`} className="flex shrink-0 items-center gap-1">
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          onClick={() => setConfirming(null)}
                          className={cn(touch && "h-10")}
                        >
                          Keep
                        </Button>
                        <Button
                          type="button"
                          size="sm"
                          variant="danger"
                          onClick={() => void remove(secret)}
                          className={cn(touch && "h-10")}
                        >
                          Delete
                        </Button>
                      </div>
                    ) : (
                      <div className="flex shrink-0 items-center gap-0.5">
                        <IconButton
                          type="button"
                          label={`Replace ${secret.name}`}
                          onClick={() => {
                            setName(secret.name);
                            setValue("");
                            setFormError(null);
                            document.getElementById(`${ids}-value`)?.focus();
                          }}
                          className={cn(touch && "h-10 w-10")}
                        >
                          <Pencil size={13} aria-hidden />
                        </IconButton>
                        <IconButton
                          type="button"
                          label={`Delete ${secret.name}`}
                          onClick={() => setConfirming(secret.name)}
                          className={cn("can-hover:hover:text-danger", touch && "h-10 w-10")}
                        >
                          <Trash2 size={13} aria-hidden />
                        </IconButton>
                      </div>
                    )}
                  </li>
                ))}
              </ul>
            )}
            {rowError ? (
              <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
                {rowError}
              </p>
            ) : null}
          </section>

          <form
            className="space-y-3 border-t border-neutral-800 pt-4"
            onSubmit={(event) => {
              event.preventDefault();
              void save();
            }}
          >
            <RailSectionLabel className="px-0">{replacing ? `Replace ${name}` : "Add a secret"}</RailSectionLabel>
            <Field
              id={`${ids}-name`}
              label="Name"
              hint="Capitals, digits and underscores, starting with a letter."
              error={name.length > 0 && !nameValid ? "Use A–Z, 0–9 and _, starting with a letter." : undefined}
            >
              <Input
                id={`${ids}-name`}
                value={name}
                spellCheck={false}
                autoCapitalize="characters"
                autoComplete="off"
                placeholder="JIRA_TOKEN"
                onChange={(event) => {
                  setName(normalizeSecretName(event.target.value));
                  setFormError(null);
                }}
                className={cn("font-mono", touch && "h-10 text-base")}
              />
            </Field>
            <Field
              id={`${ids}-value`}
              label="Value"
              error={tooLong ? "Values are limited to 64 KiB." : undefined}
              hint={
                short ? (
                  <span className="flex items-start gap-1 text-warn">
                    <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0" />
                    Under 4 characters, this value is not redacted from run logs and outputs.
                  </span>
                ) : (
                  "Write-only: it is stored on the server and never sent back."
                )
              }
            >
              <div className="relative">
                <Input
                  id={`${ids}-value`}
                  type={reveal ? "text" : "password"}
                  value={value}
                  spellCheck={false}
                  autoComplete="new-password"
                  autoCapitalize="off"
                  placeholder={replacing ? "New value" : "Value"}
                  onChange={(event) => {
                    setValue(event.target.value);
                    setFormError(null);
                  }}
                  className={cn("pr-10 font-mono", touch && "h-10 text-base")}
                />
                <button
                  type="button"
                  aria-pressed={reveal}
                  aria-label={reveal ? "Hide the value" : "Show the value while typing"}
                  title={reveal ? "Hide" : "Show while typing"}
                  onClick={() => setReveal((current) => !current)}
                  className={cn(
                    "absolute right-0.5 top-1/2 inline-flex -translate-y-1/2 items-center justify-center rounded-md text-neutral-500 transition-colors duration-150 can-hover:hover:text-neutral-200",
                    "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                    touch ? "h-9 w-9" : "h-7 w-8"
                  )}
                >
                  {reveal ? <EyeOff size={14} aria-hidden /> : <Eye size={14} aria-hidden />}
                </button>
              </div>
            </Field>
            {formError ? (
              <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
                {formError}
              </p>
            ) : null}
            <div className="flex justify-end">
              <Button type="submit" disabled={!canSave} className={cn(touch && "h-10 w-full")}>
                {saving ? <Loader2 size={14} aria-hidden className="motion-safe:animate-spin" /> : null}
                {replacing ? "Replace" : "Save secret"}
              </Button>
            </div>
          </form>
        </div>
      </div>
    </Modal>
  );
};
