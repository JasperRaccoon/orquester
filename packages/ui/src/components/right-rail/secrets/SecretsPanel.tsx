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
import { AlertTriangle, ChevronDown, ChevronRight, KeyRound, Pencil, Plus, Trash2, X } from "lucide-react";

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
import { Input } from "../../ui/input";
import { railCardClass, RailChip, RailEmptyState, RailSectionLabel, RailSegmented } from "../primitives";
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

const HOW_IT_WORKS =
  "Agents use a secret through Orquester's run_with_secrets tool: the command gets it as an environment variable, and the agent sees its output with the value masked. Commands listed under a secret run without asking; any other one asks you first.";
const STAR_HINT = "* matches any text, including other commands after ; — use it only at the end of a command you trust.";
const MATCH_HINT =
  "A run goes without asking only on this machine, in this directory (empty: the project folder or the machine's home) and setting no variables but these. In another clone of the repo, use Always allow on its card.";

// Fields are 16px on a touch screen (iOS zooms the page into anything smaller)
// and finger-tall; so are the forms' buttons.
const TEXTAREA =
  "w-full resize-y rounded-md border border-neutral-700 bg-neutral-900 px-2.5 py-1.5 font-mono text-xs text-neutral-100 placeholder:text-neutral-500 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:text-base";
const SELECT =
  "h-8 w-full rounded-md border border-neutral-700 bg-neutral-900 px-2 text-sm text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:h-10 coarse:text-base";
const TOUCH_INPUT = "coarse:h-10 coarse:text-base";
const TOUCH_BUTTON = "coarse:h-10 coarse:px-3.5";
const ICON_BUTTON =
  "inline-flex h-6 w-6 shrink-0 items-center justify-center rounded text-neutral-500 hover:bg-neutral-800 hover:text-neutral-200 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:-my-1 coarse:h-9 coarse:w-9";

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

  const renderCard = (secret: SecretSummary): React.ReactElement => (
    <SecretCard
      key={secret.id}
      secret={secret}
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
      <div className="min-h-0 flex-1 space-y-1.5 overflow-y-auto px-3 pb-3 pt-1" aria-label="Secrets">
        <p className="px-0.5 pb-1 text-xs leading-5 text-neutral-500">{HOW_IT_WORKS}</p>
        {error !== null ? (
          <div className="flex items-center gap-2 px-0.5 text-xs text-neutral-500">
            <span className="min-w-0 flex-1 break-words">{error}</span>
            <button
              type="button"
              onClick={invalidateSecrets}
              className="-my-1 shrink-0 rounded px-1.5 py-1 text-neutral-300 underline-offset-2 hover:underline focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:min-h-10"
            >
              Retry
            </button>
          </div>
        ) : null}
        {deleteError !== null ? <ErrorLine text={deleteError} /> : null}
        {creating ? (
          <NewSecretForm
            projectPath={project}
            onDone={(created) => {
              setCreating(false);
              if (created) setExpandedId(created.id);
            }}
          />
        ) : null}
        {list === undefined ? (
          error === null ? <RailEmptyState title="Loading secrets…" /> : null
        ) : sections.project.length + sections.global.length === 0 && !creating ? (
          <RailEmptyState
            title="No secrets yet"
            hint="Add a password, token or key once; agents then use it without seeing it or asking you for it again."
          />
        ) : (
          <>
            {project !== null ? (
              <RailSectionLabel className="pt-1">This project · {projectLabel(project)}</RailSectionLabel>
            ) : null}
            {project !== null && sections.project.length === 0 ? (
              <p className="px-0.5 text-xs text-neutral-500">None yet. A project secret is shared with every clone of its Git repository.</p>
            ) : null}
            {sections.project.map(renderCard)}
            <RailSectionLabel className="pt-2">Global</RailSectionLabel>
            {sections.global.length === 0 ? <p className="px-0.5 text-xs text-neutral-500">None yet. A global secret is available in every project.</p> : null}
            {sections.global.map(renderCard)}
          </>
        )}
      </div>

      <div className="shrink-0 border-t border-neutral-800 px-3 py-3 short:py-2">
        <Button type="button" onClick={() => setCreating(true)} disabled={creating} className={cn("w-full", sheet ? "h-10" : "coarse:h-10")}>
          <Plus size={14} aria-hidden />
          New secret
        </Button>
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
    <form onSubmit={submit} className={cn(railCardClass(true), "space-y-2 p-2.5")} aria-label="New secret">
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Name (the environment variable a command receives)</span>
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
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Value</span>
        <Input
          type="password"
          value={value}
          autoComplete="new-password"
          spellCheck={false}
          className={TOUCH_INPUT}
          onChange={(event) => setValue(event.target.value)}
        />
      </label>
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
          { id: "global", label: "Global", title: "Every project" }
        ]}
      />
      <ErrorLine text={error} />
      <div className="flex justify-end gap-2">
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className={TOUCH_BUTTON}
          onClick={() => {
            setValue("");
            onDone(null);
          }}
        >
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={busy || problem !== null} className={TOUCH_BUTTON}>
          {busy ? "Saving…" : "Save secret"}
        </Button>
      </div>
    </form>
  );
};

/* ── One secret ─────────────────────────────────────────────────────────── */

const SecretCard: React.FC<{
  secret: SecretSummary;
  expanded: boolean;
  onToggle: () => void;
  onDelete: () => void;
  machines: Parameters<typeof machineChoices>[0];
}> = ({ secret, expanded, onToggle, onDelete, machines }) => {
  const [editing, setEditing] = useState(false);
  const [adding, setAdding] = useState(false);
  const Chevron = expanded ? ChevronDown : ChevronRight;
  return (
    <div className={railCardClass(expanded)} data-secret={secret.id}>
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={expanded}
        className="flex w-full min-w-0 items-center gap-2 rounded-xl px-2.5 py-2 text-left focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:min-h-11"
      >
        <Chevron size={13} aria-hidden className="shrink-0 text-neutral-500" />
        <KeyRound size={13} aria-hidden className="shrink-0 text-neutral-400" />
        <span title={secret.name} className="min-w-0 flex-1 truncate font-mono text-[13px] text-neutral-100">
          {secret.name}
        </span>
        <span aria-hidden className="shrink-0 text-xs tracking-widest text-neutral-500">
          ••••••
        </span>
        {secret.short ? (
          <span title="Shorter than 4 characters: output can't mask it" className="shrink-0 text-warn">
            <AlertTriangle size={13} aria-label="Short value" />
          </span>
        ) : null}
        <RailChip title="Commands allowed to receive it without asking">{secret.allowed.length}</RailChip>
      </button>
      {expanded ? (
        <div className="space-y-2 border-t border-neutral-800 px-2.5 pb-2.5 pt-2">
          {secret.short ? (
            <p className="text-xs text-warn">This value is shorter than 4 characters, so command output can't mask it. Use a longer value if you can.</p>
          ) : null}
          {editing ? (
            <EditSecretForm secret={secret} onDone={() => setEditing(false)} />
          ) : (
            <div className="flex flex-wrap gap-1.5">
              <Button type="button" size="sm" variant="outline" onClick={() => setEditing(true)} className={TOUCH_BUTTON}>
                <Pencil size={12} aria-hidden />
                Rename or replace value
              </Button>
              <Button type="button" size="sm" variant="ghost" onClick={onDelete} className={TOUCH_BUTTON}>
                <Trash2 size={12} aria-hidden />
                Delete
              </Button>
            </div>
          )}
          <RailSectionLabel className="pt-1">Allowed commands</RailSectionLabel>
          {secret.allowed.length === 0 ? (
            <p className="px-0.5 text-xs text-neutral-500">None. Every command that uses it asks you first; choose "Always allow" on that card to list it here.</p>
          ) : (
            <ul className="space-y-1.5">
              {secret.allowed.map((entry) => (
                <AllowedCommandRow key={entry.id} secret={secret} entry={entry} machines={machines} />
              ))}
            </ul>
          )}
          {adding ? (
            <AllowedCommandForm secret={secret} machines={machines} onDone={() => setAdding(false)} />
          ) : (
            <Button type="button" size="sm" variant="ghost" onClick={() => setAdding(true)} className={TOUCH_BUTTON}>
              <Plus size={12} aria-hidden />
              Allow a command
            </Button>
          )}
        </div>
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
    <form onSubmit={submit} className="space-y-2" aria-label={`Edit ${secret.name}`}>
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Name</span>
        <Input value={name} spellCheck={false} autoComplete="off" className={cn("font-mono", TOUCH_INPUT)} onChange={(event) => setName(normalizeSecretNameInput(event.target.value))} />
      </label>
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">New value (leave empty to keep the current one)</span>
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
          className={TOUCH_BUTTON}
          onClick={() => {
            setValue("");
            onDone();
          }}
        >
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={busy || problem === "" || problem !== null} className={TOUCH_BUTTON}>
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
    <li className="rounded-lg border border-neutral-800 bg-neutral-950/40 px-2 py-1.5">
      <pre className="max-h-32 overflow-auto whitespace-pre-wrap break-all font-mono text-[11px] leading-4 text-neutral-200">{entry.command}</pre>
      {/* The meta wraps rather than cuts: a phone has no hover to read a tooltip with. */}
      <div className="mt-1 flex items-start gap-1">
        <span className="min-w-0 flex-1 break-words py-0.5 text-[11px] leading-4 text-neutral-500">
          {meta}
        </span>
        <button
          type="button"
          title="Edit"
          aria-label="Edit allowed command"
          onClick={() => setEditing(true)}
          className={ICON_BUTTON}
        >
          <Pencil size={11} aria-hidden />
        </button>
        <button
          type="button"
          title="Remove"
          aria-label="Remove allowed command"
          onClick={() => {
            setError(null);
            deleteSecretAllowedCommand(api, secret.id, entry.id).catch((failure: unknown) => setError(secretsErrorText(failure)));
          }}
          className={ICON_BUTTON}
        >
          <X size={12} aria-hidden />
        </button>
      </div>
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
    <form onSubmit={submit} className="space-y-2 rounded-lg border border-neutral-700 p-2" aria-label={entry ? "Edit allowed command" : "Allow a command"}>
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Command</span>
        <textarea
          value={command}
          rows={3}
          spellCheck={false}
          placeholder="./tools/sign-release.sh"
          className={TEXTAREA}
          onChange={(event) => setCommand(event.target.value)}
        />
      </label>
      <p className="text-[11px] leading-4 text-neutral-500">{STAR_HINT}</p>
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Runs on</span>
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
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Directory (optional)</span>
        <Input value={cwd} spellCheck={false} autoComplete="off" className={cn("font-mono", TOUCH_INPUT)} placeholder="Default directory" onChange={(event) => setCwd(event.target.value)} />
      </label>
      <label className="block space-y-1">
        <span className="text-xs text-neutral-400">Variables it may set (optional)</span>
        <Input value={envNames} spellCheck={false} autoComplete="off" className={cn("font-mono", TOUCH_INPUT)} placeholder="W, PROTECTED" onChange={(event) => setEnvNames(event.target.value)} />
      </label>
      <p className="text-[11px] leading-4 text-neutral-500">{MATCH_HINT}</p>
      <ErrorLine text={error} />
      <div className="flex justify-end gap-2">
        <Button type="button" size="sm" variant="ghost" onClick={onDone} className={TOUCH_BUTTON}>
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={busy || problem !== null} className={TOUCH_BUTTON}>
          {busy ? "Saving…" : entry ? "Save" : "Allow"}
        </Button>
      </div>
    </form>
  );
};
