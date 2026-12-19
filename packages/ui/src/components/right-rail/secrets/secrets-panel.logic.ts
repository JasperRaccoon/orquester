/**
 * The Secrets panel's pure rules: which section a secret is listed in, how a typed name is
 * normalised, what a form refuses before anything is sent, and which machines an allowed command
 * may name.
 */

import {
  SECRET_MAX_VALUE_BYTES,
  secretCommandProblem,
  secretEnvNamesProblem,
  secretNameProblem,
  type MachineSummary,
  type SecretAllowedCommand,
  type SecretSummary
} from "@orquester/api";

export interface SecretSections {
  /** The open project's secrets (its own, and its repo's other clones'). */
  project: SecretSummary[];
  global: SecretSummary[];
}

const byName = (a: SecretSummary, b: SecretSummary): number => a.name.localeCompare(b.name) || a.id.localeCompare(b.id);

/** A project list split into its two sections, each by name. */
export function secretSections(secrets: readonly SecretSummary[]): SecretSections {
  return {
    project: secrets.filter((secret) => secret.projectPath !== null).sort(byName),
    global: secrets.filter((secret) => secret.projectPath === null).sort(byName)
  };
}

/** What a name field holds as the user types: capitals, with spaces, dashes and dots read as `_`. */
export function normalizeSecretNameInput(raw: string): string {
  return raw.toUpperCase().replace(/[\s.-]/g, "_");
}

function utf8Bytes(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** Why `value` cannot be stored, or null. `required`: an edit may leave it empty (unchanged). */
export function secretValueProblem(value: string, required: boolean): string | null {
  if (value.length === 0) return required ? "Enter the value." : null;
  if (utf8Bytes(value) > SECRET_MAX_VALUE_BYTES) return `A value is at most ${SECRET_MAX_VALUE_BYTES / 1024} KB.`;
  return null;
}

/** The first problem of the new-secret form, or null when it can be sent. */
export function newSecretProblem(form: { name: string; value: string }): string | null {
  return secretNameProblem(form.name) ?? secretValueProblem(form.value, true);
}

/** The first problem of a secret's edit form (rename and/or a new value), or null; "" means nothing to save. */
export function editSecretProblem(secret: Pick<SecretSummary, "name">, form: { name: string; value: string }): string | null {
  const renamed = form.name !== secret.name;
  if (!renamed && form.value.length === 0) return "";
  return (renamed ? secretNameProblem(form.name) : null) ?? secretValueProblem(form.value, false);
}

/** The variable names typed in an allowed command's form (comma or space separated), deduplicated. */
export function parseEnvNames(text: string): string[] {
  return [...new Set(text.split(/[\s,]+/).filter((name) => name.length > 0))];
}

/** The first problem of an allowed command's form, or null. */
export function allowedCommandProblem(command: string, envNames = ""): string | null {
  return secretCommandProblem(command) ?? secretEnvNamesProblem(parseEnvNames(envNames));
}

/** What else an allowed command's row says: its directory, variables and how it matches. */
export function allowedCommandDetails(entry: Pick<SecretAllowedCommand, "cwd" | "envNames" | "exact" | "projectPath">): string[] {
  const details: string[] = [];
  if (entry.cwd !== null) details.push(`in ${entry.cwd}`);
  if (entry.envNames.length > 0) details.push(`may set ${entry.envNames.join(", ")}`);
  if (entry.exact === true) details.push("exactly as written");
  if (entry.projectPath !== undefined) details.push(`only from ${entry.projectPath.split(/[\\/]/).filter(Boolean).pop() ?? entry.projectPath}`);
  return details;
}

export interface MachineChoice {
  /** null: the Orquester host. */
  id: string | null;
  label: string;
}

export const HOST_CHOICE_LABEL = "Orquester host";

/**
 * Where an allowed command may run: the Orquester host, then each machine that may run commands
 * (Commands and SSH on, not hidden, not the daemon's own host) by name. A machine an entry already
 * names but that is no longer offered stays listed, so editing the entry does not move it silently.
 */
export function machineChoices(machines: readonly MachineSummary[] | null, current?: Pick<SecretAllowedCommand, "machineId" | "machineName">): MachineChoice[] {
  const choices: MachineChoice[] = [{ id: null, label: HOST_CHOICE_LABEL }];
  for (const machine of [...(machines ?? [])].sort((a, b) => a.name.localeCompare(b.name))) {
    if (machine.self === true || machine.visibility === "hidden" || !machine.capabilities.commands) continue;
    choices.push({ id: machine.id, label: machine.name });
  }
  if (current && current.machineId !== null && !choices.some((choice) => choice.id === current.machineId)) {
    choices.push({ id: current.machineId, label: current.machineName ?? current.machineId });
  }
  return choices;
}

/** Where an allowed command runs, in words. */
export function allowedCommandMachineLabel(entry: Pick<SecretAllowedCommand, "machineId" | "machineName">): string {
  return entry.machineId === null ? HOST_CHOICE_LABEL : (entry.machineName ?? entry.machineId);
}
