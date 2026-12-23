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

import React, { useEffect, useState } from "react";
import { AlertTriangle, ChevronRight, KeyRound, Pencil, Plus, Trash2, X } from "lucide-react";

import type { SecretAllowedCommand, SecretSummary } from "@orquester/api";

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
import { Input } from "../../ui/input";
import {
  railCardClass,
  RailEmptyState,
  RailLoading,
  RailNotice,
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
  type MachineChoice
} from "./secrets-panel.logic";

const HOW_IT_WORKS = "Kept on this server. Agents can use them, never read them.";
const RUN_HINT = "These run without asking, with the secret as an environment variable and its value masked in the output. Any other command asks you first.";
const STAR_HINT = "* matches any text, other commands after ; included. Use it only at the end of a command you trust.";
const MATCH_HINT = "On another machine, in another directory or with other variables it still asks. In another clone of the repo, use “Always allow” on its card.";

// Fields are 16px on a touch screen (iOS zooms the page into anything smaller)
// and finger-tall.
const FIELD =
  "w-full rounded-md border border-neutral-700/80 bg-neutral-900/60 text-neutral-100 transition-[border-color,box-shadow] duration-150 placeholder:text-neutral-500 can-hover:hover:border-neutral-600 focus:outline-none focus-visible:border-accent focus-visible:ring-[3px] focus-visible:ring-accent-solid/25 coarse:text-base";
const TEXTAREA = cn(FIELD, "resize-y px-2.5 py-1.5 font-mono text-xs leading-5 coarse:resize-none");
const SELECT = cn(FIELD, "h-8 px-2 text-ui coarse:h-10");
const TOUCH_INPUT = "coarse:h-10 coarse:text-base";

type Scope = "project" | "global";

function projectLabel(projectPath: string): string {
  return projectPath.split(/[\\/]/).filter(Boolean).pop() ?? projectPath;
}

const ErrorLine: React.FC<{ text: string | null }> = ({ text }) =>
  text ? (
    <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
      {text}
    </p>
  ) : null;

const FieldLabel: React.FC<{ children: React.ReactNode; note?: string }> = ({ children, note }) => (
  <span className="block text-xs font-medium text-neutral-300">
    {children}
    {note ? <span className="font-normal text-neutral-500"> {note}</span> : null}
  </span>
);

export const SecretsPanel: React.FC<RightRailPanelProps> = ({ projectPath, variant }) => {
  const api = useApi();
  const project = projectPath.length > 0 ? projectPath : null;
  const { list, error } = useSecretsList(api, project);
  const { machines } = useMachinesState();
  const [creating, setCreating] = useState(false);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [pendingDelete, setPendingDelete] = useState<SecretSummary | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  useEffect(() => {
    // The machine picker of an allowed command; the list fails soft (the host is always offered).
    const controller = new AbortController();
    loadMachines(api, controller.signal).catch(() => undefined);
    return () => controller.abort();
  }, [api]);

  const sections = secretSections(list?.secrets ?? []);
  const sheet = variant === "sheet";
  const empty = list !== undefined && sections.project.length + sections.global.length === 0 && !creating;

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
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-3 pt-0.5" aria-label="Secrets">
        {empty ? null : (
          <div className="flex items-start gap-3 pb-3">
            <p className="min-w-0 flex-1 text-pretty text-xs leading-5 text-neutral-400">{HOW_IT_WORKS}</p>
            {creating ? null : (
              <Button type="button" variant="secondary" title="New secret" onClick={() => setCreating(true)} className="shrink-0 gap-1.5 px-2.5">
                <Plus size={15} aria-hidden />
                New<span className="sr-only"> secret</span>
              </Button>
            )}
          </div>
        )}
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
        ) : (
          <>
            {project !== null ? (
              <SecretSection
                title={projectLabel(project)}
                scope="This project and every clone of its Git repository"
                empty="No secrets of its own yet."
              >
                {sections.project.map(renderCard)}
              </SecretSection>
            ) : null}
            <SecretSection title="Global" scope="Every project" empty="No global secrets yet.">
              {sections.global.map(renderCard)}
            </SecretSection>
          </>
        )}
      </div>

      <ConfirmDialog
        open={pendingDelete !== null}
        title={`Delete ${pendingDelete?.name ?? "secret"}?`}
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
  const problem = newSecretProblem({ name, value });

  const submit = (event: React.FormEvent): void => {
    event.preventDefault();
    if (busy) return;
    if (problem) {
      setError(problem);
      return;
    }
    setBusy(true);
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
      <label className="block space-y-1.5">
        <FieldLabel note="as commands receive it">Name</FieldLabel>
        <Input
          value={name}
          autoFocus
          spellCheck={false}
          autoComplete="off"
          placeholder="ANDROID_KEYSTORE_PASSWORD"
          className={cn("font-mono", TOUCH_INPUT)}
          onChange={(event) => setName(normalizeSecretNameInput(event.target.value))}
        />
      </label>
      <label className="block space-y-1.5">
        <FieldLabel note="hidden once saved">Value</FieldLabel>
        <Input
          type="password"
          value={value}
          autoComplete="new-password"
          spellCheck={false}
          className={TOUCH_INPUT}
          onChange={(event) => setValue(event.target.value)}
        />
      </label>
      <div className="space-y-1.5">
        <FieldLabel>Available in</FieldLabel>
        <RailSegmented<Scope>
        label="Where the secret applies"
        value={scope}
        onChange={setScope}
        options={[
          {
            id: "project",
            label: "This project",
            disabled: projectPath === null,
            title: projectPath === null ? "Open a project to add a project secret" : "This project and every clone of its Git repository"
          },
          { id: "global", label: "Every project", title: "Every project" }
        ]}
        />
      </div>
      <ErrorLine text={error} />
      <div className="flex justify-end gap-2">
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={() => {
            setValue("");
            onDone(null);
          }}
        >
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={busy || problem !== null}>
          {busy ? "Saving…" : "Save secret"}
        </Button>
      </div>
    </form>
  );
};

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
        <KeyRound size={14} aria-hidden className="mt-[3px] shrink-0 text-neutral-500" />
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
        <ChevronRight
          size={14}
          aria-hidden
          className={cn(
            "mt-[3px] shrink-0 text-neutral-500 transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
            expanded && "rotate-90"
          )}
        />
      </button>
      {expanded ? (
        <RailUnfold className="space-y-4 px-2.5 pb-2.5 pt-1.5">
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
                <Button type="button" size="sm" variant="secondary" onClick={() => setEditing(true)}>
                  <Pencil size={13} aria-hidden />
                  Rename or replace value
                </Button>
                <Button type="button" size="sm" variant="ghost" onClick={onDelete} className="text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger">
                  <Trash2 size={13} aria-hidden />
                  Delete
                </Button>
              </div>
            </div>
          )}
          <div className="space-y-2">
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
  const problem = editSecretProblem(secret, { name, value });

  const submit = (event: React.FormEvent): void => {
    event.preventDefault();
    if (busy || problem === "") return;
    if (problem) {
      setError(problem);
      return;
    }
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
      <label className="block space-y-1.5">
        <FieldLabel>Name</FieldLabel>
        <Input value={name} spellCheck={false} autoComplete="off" className={cn("font-mono", TOUCH_INPUT)} onChange={(event) => setName(normalizeSecretNameInput(event.target.value))} />
      </label>
      <label className="block space-y-1.5">
        <FieldLabel note="empty keeps the current one">New value</FieldLabel>
        <Input
          type="password"
          value={value}
          autoComplete="new-password"
          spellCheck={false}
          className={TOUCH_INPUT}
          onChange={(event) => setValue(event.target.value)}
        />
      </label>
      <ErrorLine text={error} />
      <div className="flex justify-end gap-2">
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={() => {
            setValue("");
            onDone();
          }}
        >
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={busy || problem === "" || problem !== null}>
          {busy ? "Saving…" : "Save"}
        </Button>
      </div>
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
      <ErrorLine text={error} />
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
  const problem = allowedCommandProblem(command, envNames);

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
      <label className="block space-y-1.5">
        <FieldLabel>Command</FieldLabel>
        <textarea
          value={command}
          rows={3}
          spellCheck={false}
          placeholder="./tools/sign-release.sh"
          className={TEXTAREA}
          onChange={(event) => setCommand(event.target.value)}
        />
      </label>
      <p className="text-micro leading-4 text-neutral-500">{STAR_HINT}</p>
      <label className="block space-y-1.5">
        <FieldLabel>Runs on</FieldLabel>
        <select
          className={SELECT}
          value={machineId ?? ""}
          onChange={(event) => setMachineId(event.target.value === "" ? null : event.target.value)}
        >
          {choices.map((choice) => (
            <option key={choice.id ?? ""} value={choice.id ?? ""}>
              {choice.label}
            </option>
          ))}
        </select>
      </label>
      <label className="block space-y-1.5">
        <FieldLabel note="(optional)">Directory</FieldLabel>
        <Input value={cwd} spellCheck={false} autoComplete="off" className={cn("font-mono", TOUCH_INPUT)} placeholder="Project folder, or home" onChange={(event) => setCwd(event.target.value)} />
      </label>
      <label className="block space-y-1.5">
        <FieldLabel note="(optional)">Variables it may set</FieldLabel>
        <Input value={envNames} spellCheck={false} autoComplete="off" className={cn("font-mono", TOUCH_INPUT)} placeholder="W, PROTECTED" onChange={(event) => setEnvNames(event.target.value)} />
      </label>
      <p className="text-micro leading-4 text-neutral-500">{MATCH_HINT}</p>
      <ErrorLine text={error} />
      <div className="flex justify-end gap-2">
        <Button type="button" size="sm" variant="ghost" onClick={onDone}>
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={busy || problem !== null}>
          {busy ? "Saving…" : entry ? "Save" : "Allow"}
        </Button>
      </div>
    </form>
  );
};
