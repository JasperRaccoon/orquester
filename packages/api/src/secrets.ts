/**
 * Secrets — the named secrets of the built-in "Secrets management" plugin (the plugin id stays
 * `secret-files`: it also keeps each repo's secret files in sync, `./secret-files.ts`).
 *
 * A secret is a value the owner types once, global or for one project (like saved prompts: a
 * project secret follows its repo to every clone with the same `repoKey`). Agents never read a
 * value: they ask Orquester to run a command with it (`run_with_secrets`), on the Orquester host or
 * on one of the owner's paired machines, and get the output back with every value masked as
 * `«secret:NAME»`. A command the owner allowed for every secret it names runs without asking;
 * any other one waits for the owner's approval card, whose "Always allow" adds it to each secret's
 * allowed commands.
 *
 * Nothing here ever carries a VALUE: names, scopes, allowed commands, runs and masked output only.
 */

import {
  SECRET_ALLOWED_COMMANDS_MAX,
  SECRET_COMMAND_MAX_CHARS,
  SECRET_MAX_VALUE_BYTES,
  SECRET_NAME_PATTERN,
  SECRETS_MAX
} from "@orquester/config";

export { SECRET_ALLOWED_COMMANDS_MAX, SECRET_COMMAND_MAX_CHARS, SECRET_MAX_VALUE_BYTES, SECRET_NAME_PATTERN, SECRETS_MAX };

// ---------------------------------------------------------------------------
// Limits (enforced by the daemon; the UI mirrors them)
// ---------------------------------------------------------------------------

/** Secrets one run may receive. */
export const SECRET_RUN_MAX_SECRETS = 20;
/** Plain (non-secret) environment variables one run may set. */
export const SECRET_RUN_MAX_ENV = 50;
/** UTF-8 bytes of one plain environment value. */
export const SECRET_RUN_MAX_ENV_VALUE_BYTES = 16 * 1024;
/** A run's time limit, in minutes: the default and the largest allowed. */
export const SECRET_RUN_DEFAULT_TIMEOUT_MINUTES = 120;
export const SECRET_RUN_MAX_TIMEOUT_MINUTES = 24 * 60;
/** Runs one chat may have running at once. */
export const SECRET_RUNS_MAX_RUNNING_PER_CHAT = 4;
/** The output tail a run keeps (stdout and stderr interleaved), in bytes. */
export const SECRET_RUN_OUTPUT_TAIL_BYTES = 64 * 1024;
/** Longest `waitMs` a run read may wait for the run to end. */
export const SECRET_RUN_MAX_WAIT_MS = 10 * 60 * 1000;
/** Values shorter than this are not masked in output (they would mask noise): the panel warns. */
export const SECRET_MIN_MASKED_LENGTH = 4;

/**
 * Plain environment variables a run may not set: each makes a shell, a loader or an interpreter
 * run code the allowed command does not name, so an allowed command could be turned into another.
 * `PATH` too: it decides which program a command name runs.
 */
export const SECRET_RUN_BLOCKED_ENV: readonly string[] = [
  "PATH",
  "IFS",
  "ENV",
  "BASH_ENV",
  "BASHOPTS",
  "SHELLOPTS",
  "PROMPT_COMMAND",
  "PS4",
  "CDPATH",
  "GLOBIGNORE",
  "LD_PRELOAD",
  "LD_LIBRARY_PATH",
  "LD_AUDIT",
  "PYTHONSTARTUP",
  "PYTHONPATH",
  "PYTHONHOME",
  "PYTHONINSPECT",
  "PERL5OPT",
  "PERL5LIB",
  "PERLLIB",
  "RUBYOPT",
  "RUBYLIB",
  "NODE_OPTIONS",
  "NODE_PATH",
  "JAVA_TOOL_OPTIONS",
  "_JAVA_OPTIONS",
  "JDK_JAVA_OPTIONS",
  "GRADLE_OPTS",
  "MAVEN_OPTS",
  "ZDOTDIR",
  "HOME",
  "SHELL",
  "GIT_CONFIG_PARAMETERS",
  "GIT_SSH",
  "GIT_SSH_COMMAND",
  "GIT_EXEC_PATH"
];

/** Why `name` cannot be a run's plain environment variable, or null when it can. */
export function secretRunEnvNameProblem(name: string): string | null {
  if (!/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(name)) return `${name.slice(0, 60)} is not an environment variable name.`;
  const upper = name.toUpperCase();
  if (SECRET_RUN_BLOCKED_ENV.includes(upper) || upper.startsWith("DYLD_") || upper.startsWith("LD_") || upper.startsWith("BASH_FUNC_")) {
    return `${name} can change which code runs, so a run may not set it.`;
  }
  return null;
}

/** Why `name` is not a secret name, or null when it is one. */
export function secretNameProblem(name: string): string | null {
  if (name.length === 0) return "Enter a name.";
  if (!SECRET_NAME_PATTERN.test(name)) return "Use capital letters, digits and _, starting with a letter or _ (an environment variable name).";
  return null;
}

// ---------------------------------------------------------------------------
// Allowed commands
// ---------------------------------------------------------------------------

/** One command line with `\r\n` and `\r` read as `\n`, as both sides of a match compare it. */
export function normalizeSecretCommand(command: string): string {
  return command.replace(/\r\n?/g, "\n");
}

/**
 * Whether `command` is what the allowed `pattern` allows: the same text exactly, or — where the
 * pattern has `*` — any text in its place (`*` matches anything, other commands after a `;`
 * included, which the panel says). Line endings are normalized on both sides; nothing else is.
 */
export function secretCommandMatches(pattern: string, command: string): boolean {
  const want = normalizeSecretCommand(pattern);
  const got = normalizeSecretCommand(command);
  if (!want.includes("*")) return want === got;
  const parts = want.split("*").map((part) => part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  return new RegExp(`^${parts.join("[\\s\\S]*")}$`).test(got);
}

/** Why `command` cannot be an allowed command, or null. */
export function secretCommandProblem(command: string): string | null {
  if (command.trim().length === 0) return "Enter a command.";
  if (command.length > SECRET_COMMAND_MAX_CHARS) return `A command is at most ${SECRET_COMMAND_MAX_CHARS} characters.`;
  if (/^[\s*]*$/.test(command)) return "A command that is only * would allow anything; name the command.";
  return null;
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/** Where a run goes: `null` is the Orquester host; else a machine id from Settings → Machines. */
export type SecretRunTarget = string | null;

export interface SecretAllowedCommand {
  id: string;
  /** The command line; `*` matches any text. */
  command: string;
  /** Where it may run: null = the Orquester host. */
  machineId: string | null;
  /** The machine's name now, when it is known. */
  machineName?: string;
  createdAt: string;
  /** `card`: added by "Always allow" on an approval card; `user`: added in the Secrets panel. */
  source: "user" | "card";
  lastUsedAt?: string;
}

/** A secret as every client sees it: never its value. */
export interface SecretSummary {
  id: string;
  name: string;
  /** `null` = global; else the project it belongs to (spelled as `ProjectSummary.path`). */
  projectPath: string | null;
  /** The repo it follows to every clone; null for a global secret or a folder without an origin. */
  repoKey: string | null;
  createdAt: string;
  updatedAt: string;
  /** The value is shorter than {@link SECRET_MIN_MASKED_LENGTH}: output cannot mask it. */
  short?: true;
  allowed: SecretAllowedCommand[];
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

export const secretsRoutes = {
  /**
   * GET `?projectPath=` → {@link SecretsListResponse}: that project's secrets (and its repo's)
   * plus the global ones; without `projectPath` the global ones only. POST
   * {@link CreateSecretRequest} → {@link SecretResponse} (the owner only).
   */
  list: "/api/secrets",
  /** PUT {@link UpdateSecretRequest} → {@link SecretResponse}; DELETE → 204 (the owner only). */
  secret: "/api/secrets/:id",
  /** POST {@link AddSecretAllowedCommandRequest} → {@link SecretResponse} (the owner only). */
  allowed: "/api/secrets/:id/allowed",
  /** PUT {@link UpdateSecretAllowedCommandRequest} → {@link SecretResponse}; DELETE → {@link SecretResponse} (the owner only). */
  allowedEntry: "/api/secrets/:id/allowed/:entryId",
  /** POST {@link StartSecretRunRequest} → {@link SecretRunResponse}: an agent's run of an allowed command. */
  runs: "/api/secret-runs",
  /** GET `?waitMs=` → {@link SecretRunResponse} (the run's own chat, or the owner). */
  run: "/api/secret-runs/:runId",
  /** POST → {@link SecretRunResponse}: stop a running run. */
  runCancel: "/api/secret-runs/:runId/cancel"
} as const;

export function secretPath(id: string): string {
  return `/api/secrets/${encodeURIComponent(id)}`;
}

export function secretAllowedPath(id: string): string {
  return `${secretPath(id)}/allowed`;
}

export function secretAllowedEntryPath(id: string, entryId: string): string {
  return `${secretAllowedPath(id)}/${encodeURIComponent(entryId)}`;
}

export function secretRunPath(runId: string): string {
  return `/api/secret-runs/${encodeURIComponent(runId)}`;
}

export function secretRunCancelPath(runId: string): string {
  return `${secretRunPath(runId)}/cancel`;
}

export interface SecretsListResponse {
  secrets: SecretSummary[];
  /** The listed project's repo identity, when it has one (a project secret then follows it). */
  projectRepoKey?: string;
}

export interface SecretResponse {
  secret: SecretSummary;
}

export interface CreateSecretRequest {
  name: string;
  value: string;
  /** `null` (or absent) = global. */
  projectPath?: string | null;
}

/** Either field, or both. The value is replaced whole; it is never read back. */
export interface UpdateSecretRequest {
  name?: string;
  value?: string;
}

export interface AddSecretAllowedCommandRequest {
  command: string;
  /** null (or absent) = the Orquester host. */
  machineId?: string | null;
}

export interface UpdateSecretAllowedCommandRequest {
  command?: string;
  machineId?: string | null;
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

/**
 * - `running`
 * - `succeeded` / `failed` — exited 0 / with another code or a signal
 * - `cancelled` — stopped by `cancel` (or its chat closed)
 * - `timed_out` — stopped at its time limit
 * - `lost` — it could not be followed to its end (the machine's link failed, Orquester restarted)
 */
export type SecretRunStatus = "running" | "succeeded" | "failed" | "cancelled" | "timed_out" | "lost";
export const SECRET_RUN_STATUSES: readonly SecretRunStatus[] = ["running", "succeeded", "failed", "cancelled", "timed_out", "lost"];

export interface SecretRunSummary {
  runId: string;
  /** The chat that started it; null for another caller. */
  threadId: string | null;
  /** The names of the secrets it received. */
  secrets: string[];
  command: string;
  machineId: string | null;
  /** "Orquester host" or the machine's name. */
  machineName: string;
  /** The directory it runs in, as the target spells it; null: the target's default. */
  cwd: string | null;
  status: SecretRunStatus;
  exitCode: number | null;
  signal: string | null;
  startedAt: string;
  finishedAt: string | null;
  /** The time limit it is stopped at. */
  deadlineAt: string;
  /** The output tail (stdout and stderr interleaved) with every value masked as `«secret:NAME»`. */
  output: string;
  /** Output bytes produced in all (the tail keeps the last {@link SECRET_RUN_OUTPUT_TAIL_BYTES}). */
  outputBytes: number;
  /** Why it ended `lost`, or could not start. */
  problem?: string;
}

export interface StartSecretRunRequest {
  /** The secret names (each the caller's project's, or global). */
  secrets: string[];
  command: string;
  /** null (or absent): the Orquester host. */
  machineId?: string | null;
  /** On the host: inside the caller's project (default: its root). On a machine: an absolute path (default: the home directory). */
  cwd?: string;
  /** Plain environment variables (not secrets); see {@link secretRunEnvNameProblem}. */
  env?: Record<string, string>;
  timeoutMinutes?: number;
}

export interface SecretRunResponse {
  run: SecretRunSummary;
}

/** Refusal codes (`{ code, message }` bodies). A message never quotes a value. */
export type SecretsErrorCode =
  | "SECRETS_DISABLED" // 409 — the plugin is off
  | "SECRETS_UNAVAILABLE" // 503 — secrets.json could not be read; changes are refused
  | "INVALID_REQUEST" // 400
  | "SECRET_NOT_FOUND" // 404
  | "SECRET_EXISTS" // 409 — that name is taken in that scope
  | "SECRETS_FULL" // 409 — over SECRETS_MAX or SECRET_ALLOWED_COMMANDS_MAX
  | "OWNER_ONLY" // 403 — only the owner changes secrets and their allowed commands
  | "COMMAND_NOT_ALLOWED" // 403 — the command is not allowed for every secret it names
  | "MACHINE_NOT_FOUND" // 404
  | "MACHINE_UNAVAILABLE" // 409 — not paired, not connected, or Commands is off
  | "RUN_NOT_FOUND" // 404
  | "RUN_LIMIT" // 409
  | "RUN_FAILED" // 502 — the command could not be started
  | "SECRETS_ERROR"; // 500

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/** The `/events` channel a change of any secret (or its allowed commands) goes out on. */
export const SECRETS_CHANNEL = "secrets";
/** Payload: {@link SecretsChangedPayload}. Clients refetch their list. */
export const SECRETS_CHANGED = "secrets.changed";

export interface SecretsChangedPayload {
  /** The secret that changed or was deleted. */
  id: string;
  deleted?: true;
}
