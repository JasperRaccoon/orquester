/**
 * The right rail's Secrets panel (Secrets management plugin): the open project's secrets and the
 * global ones. A value is typed once and never shown again — it can only be replaced. Agents use
 * a secret by asking Orquester to run a command with it (`run_with_secrets`): the command gets it
 * as an environment variable and the agent reads the output with the value masked. Each secret
 * lists the commands allowed to receive it without asking; any other command waits for an
 * approval card, whose "Always allow" adds it here.
 *
 * A typed value lives in this component's state only, from the field to one request body, and is
 * cleared once sent or cancelled: never in a store, never persisted.
 */

import React, { useEffect, useId, useRef, useState } from "react";
import { AlertTriangle, ChevronUp, KeyRound, Pencil, Plus, Trash2, X } from "lucide-react";

import { secretCommandProblem, secretEnvNamesProblem, secretNameProblem, type SecretAllowedCommand, type SecretSummary } from "@orquester/api";

import { useApi } from "../../../context/orquester-context";
import { cn } from "../../../lib/cn";
import { loadMachines, useMachinesState } from "../../../lib/machines/store";
import { relativeTime } from "../../../lib/relative-time";
import { secretsErrorText } from "../../../lib/secrets/errors";
import { useSecretsList } from "../../../lib/secrets/hooks";
import {
  addSecretAllowedCommand,
  createSecret,
  deleteSecret,
  deleteSecretAllowedCommand,
  invalidateSecrets,
  updateSecret,
  updateSecretAllowedCommand
} from "../../../lib/secrets/store";
import { Button } from "../../ui/button";
import { ConfirmDialog } from "../../ui/confirm-dialog";
import { IconButton } from "../../ui/icon-button";
import { Input, Select, Textarea } from "../../ui/input";
import { describedBy, Field, FieldError, FIELD_LABEL, Hint, TOUCH_FIELD } from "../form";
import {
  railCardClass,
  RailEmptyState,
  RailLoading,
  RailNotice,
  RailSearchInput,
  RailSectionLabel,
  RailSegmented,
  RailUnfold
} from "../primitives";
import type { RightRailPanelProps } from "../types";
import {
  allowedCommandDetails,
  allowedCommandMachineLabel,
  allowedCommandProblem,
  editSecretProblem,
  machineChoices,
  newSecretProblem,
  normalizeSecretNameInput,
  parseEnvNames,
  secretSections,
  secretValueProblem,
  type MachineChoice
} from "./secrets-panel.logic";

const HOW_IT_WORKS = "Kept on this server. Agents can use them, never read them.";
const RUN_HINT = "These get the secret as an environment variable without asking; its value is masked in their output. Any other command asks you first.";
const STAR_HINT = "* matches any text, other commands after ; included. Use it only at the end of a command you trust.";
const MATCH_HINT = "On another machine, in another directory or with other variables it still asks. In another clone of the repo, use “Always allow” on its card.";

type Scope = "project" | "global";

function projectLabel(projectPath: string): string {
  return projectPath.split(/[\\/]/).filter(Boolean).pop() ?? projectPath;
}

export const SecretsPanel: React.FC<RightRailPanelProps> = ({ projectPath, variant }) => {
  const api = useApi();
  const project = projectPath.length > 0 ? projectPath : null;
  const { list, error } = useSecretsList(api, project);
  const { machines } = useMachinesState();
  const [creating, setCreating] = useState(false);
  const [query, setQuery] = useState("");
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [pendingDelete, setPendingDelete] = useState<SecretSummary | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  useEffect(() => {
    // The machine picker of an allowed command; the list fails soft (the host is always offered).
    const controller = new AbortController();
    loadMachines(api, controller.signal).catch(() => undefined);
    return () => controller.abort();
  }, [api]);

  const secrets = list?.secrets ?? [];
  // Names are capitals; a search is typed as it comes.
  const wanted = normalizeSecretNameInput(query.trim());
  const searching = wanted.length > 0;
  const sections = secretSections(searching ? secrets.filter((secret) => secret.name.includes(wanted)) : secrets);
  const matches = sections.project.length + sections.global.length;
  const sheet = variant === "sheet";
  const empty = list !== undefined && secrets.length === 0 && !creating;

  const renderCard = (secret: SecretSummary): React.ReactElement => (
    <SecretCard
      key={secret.id}
      secret={secret}
      sheet={sheet}
      expanded={expandedId === secret.id}
      onToggle={() => setExpandedId((current) => (current === secret.id ? null : secret.id))}
      onDelete={() => {
        setDeleteError(null);
        setPendingDelete(secret);
      }}
      machines={machines}
    />
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {empty || (list === undefined && error !== null) ? null : (
        <div className="flex shrink-0 items-center gap-2 px-3 pb-2 pt-0.5 short:pb-1.5">
          <RailSearchInput value={query} onChange={setQuery} placeholder="Search secrets…" />
          <Button type="button" variant="secondary" title="New secret" disabled={creating} onClick={() => setCreating(true)} className="shrink-0 gap-1.5 px-2.5">
            <Plus size={15} aria-hidden />
            New<span className="sr-only"> secret</span>
          </Button>
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-3 pt-1" aria-label="Secrets">
        {error !== null ? (
          <div className="pb-2">
            <RailNotice tone="neutral" onRetry={invalidateSecrets}>
              {error}
            </RailNotice>
          </div>
        ) : null}
        {deleteError !== null ? (
          <div className="pb-2">
            <RailNotice onDismiss={() => setDeleteError(null)}>{deleteError}</RailNotice>
          </div>
        ) : null}
        {creating ? (
          <RailUnfold className="pb-3">
            <NewSecretForm
              projectPath={project}
              onDone={(created) => {
                setCreating(false);
                if (created) setExpandedId(created.id);
              }}
            />
          </RailUnfold>
        ) : null}
        {list === undefined ? (
          error === null ? <RailLoading label="Loading secrets" className="-mx-1.5" /> : null
        ) : empty ? (
          <RailEmptyState
            icon={<KeyRound size={22} strokeWidth={1.5} />}
            title="No secrets yet"
            hint="Add a password, token or key once. Agents then use it in commands without seeing it or asking you for it again."
            action={
              <Button type="button" onClick={() => setCreating(true)}>
                <Plus size={14} aria-hidden />
                New secret
              </Button>
            }
          />
        ) : searching && matches === 0 ? (
          <RailEmptyState
            title={`No secrets match “${query.trim()}”`}
            action={
              <Button type="button" size="sm" variant="secondary" onClick={() => setQuery("")}>
                Clear search
              </Button>
            }
          />
        ) : (
          <>
            {project !== null && (!searching || sections.project.length > 0) ? (
              <SecretSection
                title={projectLabel(project)}
                scope="This project and every clone of its Git repository"
                empty="No secrets of its own yet."
              >
                {sections.project.map(renderCard)}
              </SecretSection>
            ) : null}
            {!searching || sections.global.length > 0 ? (
              <SecretSection title="Global" scope="Every project" empty="No global secrets yet.">
                {sections.global.map(renderCard)}
              </SecretSection>
            ) : null}
            {searching ? null : <p className="text-pretty px-1 text-xs leading-4 text-neutral-500">{HOW_IT_WORKS}</p>}
          </>
        )}
      </div>

      <ConfirmDialog
        open={pendingDelete !== null}
        title={`Delete the secret “${pendingDelete?.name ?? ""}”?`}
        message="Commands that use it stop receiving it, and its allowed commands are removed. This can't be undone."
        onCancel={() => setPendingDelete(null)}
        onConfirm={() => {
          const target = pendingDelete;
          setPendingDelete(null);
          if (!target) return;
          deleteSecret(api, target.id).catch((failure: unknown) => setDeleteError(secretsErrorText(failure)));
        }}
      />
    </div>
  );
};

/** One reach of secrets, headed by its name and by who can use what is in it. */
const SecretSection: React.FC<{ title: string; scope: string; empty: string; children: React.ReactElement[] }> = ({
  title,
  scope,
  empty,
  children
}) => (
  <section className="pb-4">
    <RailSectionLabel count={children.length} className="px-1">
      {title}
    </RailSectionLabel>
    <p className="px-1 pb-1.5 text-micro text-neutral-500">{scope}</p>
    {children.length === 0 ? <p className="px-1 text-xs text-neutral-400">{empty}</p> : <div className="-mx-1.5 space-y-0.5">{children}</div>}
  </section>
);

/* ── New secret ─────────────────────────────────────────────────────────── */

const NewSecretForm: React.FC<{ projectPath: string | null; onDone: (created: SecretSummary | null) => void }> = ({ projectPath, onDone }) => {
  const api = useApi();
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const [scope, setScope] = useState<Scope>(projectPath !== null ? "project" : "global");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // What is missing is said once Save was pressed, at its field.
  const [tried, setTried] = useState(false);
  const ids = useId();
  const nameRef = useRef<HTMLInputElement>(null);
  const valueRef = useRef<HTMLInputElement>(null);
  const nameProblem = secretNameProblem(name);
  const valueProblem = secretValueProblem(value, true);
  const nameError = tried && nameProblem ? nameProblem : undefined;
  const valueError = tried && !busy && valueProblem ? valueProblem : undefined;

  const submit = (event: React.FormEvent): void => {
    event.preventDefault();
    if (busy) return;
    setTried(true);
    if (newSecretProblem({ name, value })) {
      (nameProblem ? nameRef : valueRef).current?.focus();
      return;
    }
    setBusy(true);
    setTried(false);
    setError(null);
    const sent = value;
    // The value leaves state now: it lives in the request body alone from here on.
    setValue("");
    createSecret(api, { name, value: sent, projectPath: scope === "project" ? projectPath : null }).then(
      (created) => onDone(created),
      (failure: unknown) => {
        setBusy(false);
        setError(`${secretsErrorText(failure)} Type the value again to retry.`);
      }
    );
  };

  return (
    <form onSubmit={submit} className={cn(railCardClass(true), "space-y-3 p-3")} aria-label="New secret">
      <h3 className="text-ui font-medium text-neutral-50">New secret</h3>
      <Field id={`${ids}-name`} label="Name" note="as commands receive it" error={nameError}>
        <Input
          ref={nameRef}
          id={`${ids}-name`}
          value={name}
          autoFocus
          spellCheck={false}
          autoComplete="off"
          placeholder="ANDROID_KEYSTORE_PASSWORD"
          aria-invalid={nameError !== undefined || undefined}
          aria-describedby={describedBy(`${ids}-name`, nameError)}
          className={cn("font-mono", TOUCH_FIELD)}
          onChange={(event) => setName(normalizeSecretNameInput(event.target.value))}
        />
      </Field>
      <Field id={`${ids}-value`} label="Value" note="hidden once saved" error={valueError}>
        <Input
          ref={valueRef}
          id={`${ids}-value`}
          type="password"
          value={value}
          autoComplete="new-password"
          spellCheck={false}
          aria-invalid={valueError !== undefined || undefined}
          aria-describedby={describedBy(`${ids}-value`, valueError)}
          className={TOUCH_FIELD}
          onChange={(event) => setValue(event.target.value)}
        />
      </Field>
      <div className="space-y-1.5">
        <p className={FIELD_LABEL}>Available in</p>
        <RailSegmented<Scope>
          label="Where the secret applies"
          value={scope}
          onChange={setScope}
          options={[
            { id: "global", label: "Every project" },
            {
              id: "project",
              label: "This project",
              disabled: projectPath === null,
              title: projectPath === null ? "Open a project to add a project secret" : "This project and every clone of its Git repository"
            }
          ]}
        />
      </div>
      {error !== null ? <FieldError announce>{error}</FieldError> : null}
      <FormButtons
        busy={busy}
        submit="Save"
        onCancel={() => {
          setValue("");
          onDone(null);
        }}
      />
    </form>
  );
};

/** A form's last line: the way out, then the one thing it does. */
const FormButtons: React.FC<{ busy: boolean; submit: string; disabled?: boolean; onCancel: () => void }> = ({ busy, submit, disabled = false, onCancel }) => (
  <div className="flex justify-end gap-2 pt-1">
    <Button type="button" variant="ghost" onClick={onCancel}>
      Cancel
    </Button>
    <Button type="submit" disabled={busy || disabled}>
      {busy ? "Saving…" : submit}
    </Button>
  </div>
);

/* ── One secret ─────────────────────────────────────────────────────────── */

/** What the row says under the name: how often it would ask, and whether output can hide it. */
function askLine(secret: SecretSummary): string {
  const count = secret.allowed.length;
  return count === 0 ? "Always asks first" : `${count} ${count === 1 ? "command runs" : "commands run"} without asking`;
}

const SecretCard: React.FC<{
  secret: SecretSummary;
  sheet: boolean;
  expanded: boolean;
  onToggle: () => void;
  onDelete: () => void;
  machines: Parameters<typeof machineChoices>[0];
}> = ({ secret, sheet, expanded, onToggle, onDelete, machines }) => {
  const [editing, setEditing] = useState(false);
  const [adding, setAdding] = useState(false);
  const updated = relativeTime(secret.updatedAt);
  return (
    <div className={railCardClass(expanded)} data-secret={secret.id}>
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={expanded}
        className={cn(
          "flex w-full min-w-0 items-start gap-2.5 rounded-lg px-2.5 text-left focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
          sheet ? "py-2.5" : "py-2 coarse:py-2.5"
        )}
      >
        <span className="min-w-0 flex-1">
          <span
            title={expanded ? undefined : secret.name}
            className={cn("block font-mono text-ui text-neutral-100", expanded ? "[overflow-wrap:anywhere]" : "truncate")}
          >
            {secret.name}
          </span>
          <span className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs text-neutral-400">
            {askLine(secret)}
            {secret.short ? (
              <span title="Shorter than 4 characters: output can't mask it" className="inline-flex items-center gap-1 text-warn">
                <AlertTriangle size={12} aria-hidden /> Short value
              </span>
            ) : null}
          </span>
        </span>
        {expanded ? <ChevronUp size={14} aria-hidden className="mt-[3px] shrink-0 text-neutral-500" /> : null}
      </button>
      {expanded ? (
        <RailUnfold className="space-y-4 px-2.5 pb-3 pt-1.5">
          {secret.short ? (
            <p className="text-xs leading-5 text-warn">Under 4 characters, so command output can't mask it. Use a longer value if you can.</p>
          ) : null}
          {editing ? (
            <EditSecretForm secret={secret} onDone={() => setEditing(false)} />
          ) : (
            <div className="space-y-2">
              <p className="text-xs text-neutral-400">
                <span aria-hidden className="mr-2 font-mono text-neutral-300">
                  ••••••••
                </span>
                {updated ? `Hidden · updated ${updated}` : "Hidden"}
              </p>
              <div className="flex flex-wrap gap-1.5">
                <Button type="button" size="sm" variant="secondary" title="Rename it or replace its value" onClick={() => setEditing(true)}>
                  <Pencil size={13} aria-hidden />
                  Edit
                </Button>
                <Button type="button" size="sm" variant="ghost" onClick={onDelete} className="text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger">
                  <Trash2 size={13} aria-hidden />
                  Delete
                </Button>
              </div>
            </div>
          )}
          {/* One thing at a time: while it is being edited, its commands wait. */}
          <div className="space-y-2" hidden={editing}>
            <div>
              <RailSectionLabel count={secret.allowed.length > 0 ? secret.allowed.length : undefined} className="px-0">
                Allowed commands
              </RailSectionLabel>
              <p className="mt-0.5 text-xs leading-5 text-neutral-500">
                {secret.allowed.length === 0
                  ? "None: every command that uses it asks you first. “Always allow” on that card lists it here."
                  : RUN_HINT}
              </p>
            </div>
            {secret.allowed.length > 0 ? (
              <ul className="space-y-2.5">
                {secret.allowed.map((entry) => (
                  <AllowedCommandRow key={entry.id} secret={secret} entry={entry} machines={machines} />
                ))}
              </ul>
            ) : null}
            {adding ? (
              <AllowedCommandForm secret={secret} machines={machines} onDone={() => setAdding(false)} />
            ) : (
              <Button type="button" size="sm" variant="ghost" onClick={() => setAdding(true)} className="-ml-2.5 coarse:-ml-3.5">
                <Plus size={13} aria-hidden />
                Allow a command
              </Button>
            )}
          </div>
        </RailUnfold>
      ) : null}
    </div>
  );
};

const EditSecretForm: React.FC<{ secret: SecretSummary; onDone: () => void }> = ({ secret, onDone }) => {
  const api = useApi();
  const [name, setName] = useState(secret.name);
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Null: it can be sent; "": nothing changed yet.
  const problem = editSecretProblem(secret, { name, value });
  const ids = useId();
  const nameError = name !== secret.name ? (secretNameProblem(name) ?? undefined) : undefined;
  const valueError = secretValueProblem(value, false) ?? undefined;

  const submit = (event: React.FormEvent): void => {
    event.preventDefault();
    if (busy || problem !== null) return;
    setBusy(true);
    setError(null);
    const sent = value;
    setValue("");
    updateSecret(api, secret.id, { ...(name !== secret.name ? { name } : {}), ...(sent.length > 0 ? { value: sent } : {}) }).then(onDone, (failure: unknown) => {
      setBusy(false);
      setError(`${secretsErrorText(failure)}${sent.length > 0 ? " Type the value again to retry." : ""}`);
    });
  };

  return (
    <form onSubmit={submit} className="space-y-3" aria-label={`Edit ${secret.name}`}>
      <Field id={`${ids}-name`} label="Name" error={nameError}>
        <Input
          id={`${ids}-name`}
          value={name}
          autoFocus
          spellCheck={false}
          autoComplete="off"
          aria-invalid={nameError !== undefined || undefined}
          aria-describedby={describedBy(`${ids}-name`, nameError)}
          className={cn("font-mono", TOUCH_FIELD)}
          onChange={(event) => setName(normalizeSecretNameInput(event.target.value))}
        />
      </Field>
      <Field id={`${ids}-value`} label="New value" note="empty keeps the current one" error={valueError}>
        <Input
          id={`${ids}-value`}
          type="password"
          value={value}
          autoComplete="new-password"
          spellCheck={false}
          aria-invalid={valueError !== undefined || undefined}
          aria-describedby={describedBy(`${ids}-value`, valueError)}
          className={TOUCH_FIELD}
          onChange={(event) => setValue(event.target.value)}
        />
      </Field>
      {error !== null ? <FieldError announce>{error}</FieldError> : null}
      <FormButtons
        busy={busy}
        submit="Save"
        disabled={problem !== null}
        onCancel={() => {
          setValue("");
          onDone();
        }}
      />
    </form>
  );
};

/* ── Allowed commands ───────────────────────────────────────────────────── */

const AllowedCommandRow: React.FC<{ secret: SecretSummary; entry: SecretAllowedCommand; machines: Parameters<typeof machineChoices>[0] }> = ({
  secret,
  entry,
  machines
}) => {
  const api = useApi();
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (editing) {
    return (
      <li>
        <AllowedCommandForm secret={secret} entry={entry} machines={machines} onDone={() => setEditing(false)} />
      </li>
    );
  }
  const meta = [
    allowedCommandMachineLabel(entry),
    ...allowedCommandDetails(entry),
    entry.source === "card" ? "allowed from an approval card" : "added by you",
    entry.lastUsedAt ? `used ${relativeTime(entry.lastUsedAt)}` : "never used"
  ].join(" · ");
  return (
    <li>
      <div className="flex items-start gap-0.5">
        <pre className="max-h-32 min-w-0 flex-1 overflow-auto whitespace-pre-wrap break-all rounded-md bg-neutral-950/70 px-2 py-1.5 font-mono text-micro leading-4 text-neutral-200 coarse:py-3">
          {entry.command}
        </pre>
        <IconButton label="Edit allowed command" title="Edit" onClick={() => setEditing(true)}>
          <Pencil size={13} aria-hidden />
        </IconButton>
        <IconButton
          label="Remove allowed command"
          title="Remove"
          onClick={() => {
            setError(null);
            deleteSecretAllowedCommand(api, secret.id, entry.id).catch((failure: unknown) => setError(secretsErrorText(failure)));
          }}
        >
          <X size={14} aria-hidden />
        </IconButton>
      </div>
      {/* The meta wraps rather than cuts: a phone has no hover to read a tooltip with. */}
      <p className="mt-1 px-2 text-micro text-neutral-500 [overflow-wrap:anywhere]">{meta}</p>
      {error !== null ? <FieldError announce className="mt-1 px-2">{error}</FieldError> : null}
    </li>
  );
};

const AllowedCommandForm: React.FC<{
  secret: SecretSummary;
  entry?: SecretAllowedCommand;
  machines: Parameters<typeof machineChoices>[0];
  onDone: () => void;
}> = ({ secret, entry, machines, onDone }) => {
  const api = useApi();
  const [command, setCommand] = useState(entry?.command ?? "");
  const [machineId, setMachineId] = useState<string | null>(entry?.machineId ?? null);
  const [cwd, setCwd] = useState(entry?.cwd ?? "");
  const [envNames, setEnvNames] = useState((entry?.envNames ?? []).join(", "));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const choices: MachineChoice[] = machineChoices(machines, entry);
  const ids = useId();
  const problem = allowedCommandProblem(command, envNames);
  const commandError = command.trim().length > 0 ? (secretCommandProblem(command) ?? undefined) : undefined;
  const envError = secretEnvNamesProblem(parseEnvNames(envNames)) ?? undefined;

  const submit = (event: React.FormEvent): void => {
    event.preventDefault();
    if (busy) return;
    if (problem) {
      setError(problem);
      return;
    }
    setBusy(true);
    setError(null);
    const request = { command, machineId, cwd: cwd.trim().length > 0 ? cwd.trim() : null, envNames: parseEnvNames(envNames) };
    const sent = entry ? updateSecretAllowedCommand(api, secret.id, entry.id, request) : addSecretAllowedCommand(api, secret.id, request);
    sent.then(onDone, (failure: unknown) => {
      setBusy(false);
      setError(secretsErrorText(failure));
    });
  };

  return (
    <form onSubmit={submit} className="space-y-3 rounded-md bg-neutral-950/70 p-2.5" aria-label={entry ? "Edit allowed command" : "Allow a command"}>
      <Field id={`${ids}-command`} label="Command" hint={STAR_HINT} error={commandError}>
        <Textarea
          id={`${ids}-command`}
          value={command}
          rows={3}
          autoFocus
          spellCheck={false}
          placeholder="./tools/sign-release.sh"
          aria-invalid={commandError !== undefined || undefined}
          aria-describedby={describedBy(`${ids}-command`, commandError, STAR_HINT)}
          className="font-mono text-xs leading-5 coarse:text-base"
          onChange={(event) => setCommand(event.target.value)}
        />
      </Field>
      <Field id={`${ids}-machine`} label="Runs on">
        <Select
          id={`${ids}-machine`}
          className="coarse:text-base"
          value={machineId ?? ""}
          onChange={(event) => setMachineId(event.target.value === "" ? null : event.target.value)}
        >
          {choices.map((choice) => (
            <option key={choice.id ?? ""} value={choice.id ?? ""} className="bg-neutral-900">
              {choice.label}
            </option>
          ))}
        </Select>
      </Field>
      <Field id={`${ids}-cwd`} label="Directory" optional>
        <Input
          id={`${ids}-cwd`}
          value={cwd}
          spellCheck={false}
          autoComplete="off"
          className={cn("font-mono", TOUCH_FIELD)}
          placeholder="Project folder, or home"
          onChange={(event) => setCwd(event.target.value)}
        />
      </Field>
      <Field id={`${ids}-env`} label="Variables it may set" optional error={envError}>
        <Input
          id={`${ids}-env`}
          value={envNames}
          spellCheck={false}
          autoComplete="off"
          aria-invalid={envError !== undefined || undefined}
          aria-describedby={describedBy(`${ids}-env`, envError)}
          className={cn("font-mono", TOUCH_FIELD)}
          placeholder="W, PROTECTED"
          onChange={(event) => setEnvNames(event.target.value)}
        />
      </Field>
      <Hint>{MATCH_HINT}</Hint>
      {error !== null ? <FieldError announce>{error}</FieldError> : null}
      <FormButtons busy={busy} submit={entry ? "Save" : "Allow"} disabled={problem !== null} onCancel={onDone} />
    </form>
  );
};
