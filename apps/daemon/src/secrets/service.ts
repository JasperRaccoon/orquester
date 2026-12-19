// Secrets management — the named secrets store, `<appdir>/daemon/secrets.json` (always 0600).
//
// A secret is global or belongs to one project; a project secret follows its repo (`repoKey`) to
// every clone, like a saved prompt. Values reach only the run engine (`runs.ts`, through
// `resolveForRun`) and are never logged or answered: every summary carries names, scopes and
// allowed commands. Only the owner (the `user` principal) changes a secret or its allowed
// commands; the one other writer is "Always allow" on an approval card the owner answered
// (`rememberCommand`, reached only through the daemon-internal approved-run port).
//
// Durability: a file that does not parse is moved aside to `.corrupt-<stamp>` and the store starts
// empty; a file of a version this build does not know (a newer build's), one that cannot even be
// read, or a corrupt one that cannot be moved is never written over, and every mutation answers
// 503 `SECRETS_UNAVAILABLE`. Writes are chained and atomic, and the mode is
// forced back to 0600 after every write. Records this build cannot read are written back verbatim.

import { randomBytes } from "node:crypto";
import { chmod, readFile, realpath, rename, stat } from "node:fs/promises";
import { isAbsolute, join } from "node:path";

import {
  normalizeSecretCommand,
  secretAllowedCommandAllows,
  secretCommandProblem,
  secretEnvNamesProblem,
  secretNameProblem,
  SECRET_MIN_MASKED_LENGTH,
  type SecretAllowedCommand,
  type SecretRunShape,
  type SecretsChangedPayload,
  type SecretsErrorCode,
  type SecretsListResponse,
  type SecretSummary
} from "@orquester/api";
import type { CallerPrincipal } from "@orquester/api/agent-chat";
import {
  createDefaultSecretsFile,
  parseSecretsFile,
  secretScopeKey,
  serializeSecretsFile,
  SECRET_ALLOWED_COMMANDS_MAX,
  SECRET_ALLOWED_ID_PATTERN,
  SECRET_ID_PATTERN,
  SECRET_MAX_VALUE_BYTES,
  SECRETS_MAX,
  type SecretsFile,
  type StoredSecret,
  type StoredSecretAllowedCommand
} from "@orquester/config";
import { assertInsideFsRoot } from "@orquester/config/fs";

import { writeFileAtomic } from "../agent-hooks.ts";
import { GitService } from "../git.ts";
import { describeProjectPath } from "../recent-projects.ts";
import { repoKeyOf } from "../workflows/git-remote/remote-url.ts";

export class SecretsError extends Error {
  constructor(
    readonly status: number,
    readonly code: SecretsErrorCode,
    message: string
  ) {
    super(message);
    this.name = "SecretsError";
  }
}

export interface SecretsLogger {
  warn(message: string): void;
  error(message: string): void;
}

export interface SecretsServiceOptions {
  /** `secretsStorePath(baseDir)`. */
  file: string;
  /** A project secret's path must be exactly `<workspacesDir>/<workspace>/<project>`… */
  workspacesDir: () => string;
  /** …and must realpath inside this sandbox root. */
  fsRoot: () => string;
  git?: Pick<GitService, "remoteUrl" | "topLevel">;
  /** Whether the plugin is on: every change is refused (409 `SECRETS_DISABLED`) while it is off. */
  enabled: () => boolean;
  /** A machine's name now, for the summaries (undefined when unknown). */
  machineName?: (machineId: string) => string | undefined;
  /** After every change: names only. */
  publish?: (payload: SecretsChangedPayload) => void;
  logger?: SecretsLogger;
  now?: () => number;
}

/** The secrets one run receives, resolved for its project: name → value (host-only). */
export interface ResolvedRunSecrets {
  secrets: StoredSecret[];
  values: Record<string, string>;
}

const OWNER_ONLY = "Only you can change secrets and their allowed commands, in the Secrets panel.";

function newId(prefix: "sec" | "cmd"): string {
  return `${prefix}_${randomBytes(12).toString("base64url")}`;
}

function excerpt(value: string, max = 120): string {
  return value.length > max ? `${value.slice(0, max)}…` : value;
}

function fieldsOf(input: unknown): Record<string, unknown> {
  if (typeof input !== "object" || input === null || Array.isArray(input)) {
    throw new SecretsError(400, "INVALID_REQUEST", "The request body must be a JSON object.");
  }
  return input as Record<string, unknown>;
}

function invalid(message: string): SecretsError {
  return new SecretsError(400, "INVALID_REQUEST", message);
}

function checkValue(value: unknown): string {
  if (typeof value !== "string" || value.length === 0) throw invalid("Enter the secret's value.");
  if (Buffer.byteLength(value, "utf8") > SECRET_MAX_VALUE_BYTES) throw invalid(`A secret's value is at most ${SECRET_MAX_VALUE_BYTES / 1024} KiB.`);
  return value;
}

function checkName(value: unknown): string {
  if (typeof value !== "string") throw invalid("name must be a string.");
  const problem = secretNameProblem(value);
  if (problem) throw invalid(`${excerpt(value, 70)}: ${problem}`);
  return value;
}

function checkCommand(value: unknown): string {
  if (typeof value !== "string") throw invalid("command must be a string.");
  const problem = secretCommandProblem(value);
  if (problem) throw invalid(problem);
  return normalizeSecretCommand(value);
}

function checkCwd(value: unknown): string | null {
  if (value === undefined || value === null || value === "") return null;
  if (typeof value !== "string" || value.length > 4096 || value.includes("\u0000")) throw invalid("cwd must be a directory, or null for the default one.");
  return value;
}

function checkEnvNames(value: unknown): string[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value) || value.some((name) => typeof name !== "string")) throw invalid("envNames must be a list of variable names.");
  const names = [...new Set(value as string[])];
  const problem = secretEnvNamesProblem(names);
  if (problem) throw invalid(problem);
  return names;
}

function sameNames(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((name) => b.includes(name));
}

function checkMachineId(value: unknown): string | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "string" || value.length === 0 || value.length > 200) throw invalid("machineId must be a machine id, or null for the Orquester host.");
  return value;
}

/** A copy that a failed write can never half-apply to the live data. */
function cloneFile(file: SecretsFile): SecretsFile {
  return {
    version: 1,
    secrets: file.secrets.map((secret) => ({ ...secret, allowed: secret.allowed.map((entry) => ({ ...entry })) })),
    rejected: file.rejected,
    extra: file.extra
  };
}

export class SecretsService {
  private data: SecretsFile = createDefaultSecretsFile();
  /** Every change runs alone, read to write: two at once never compute from the same old data. */
  private queue: Promise<unknown> = Promise.resolve();
  private blockedReason: string | null = null;
  private readonly logger: SecretsLogger;
  private readonly git: Pick<GitService, "remoteUrl" | "topLevel">;
  private readonly now: () => number;

  constructor(private readonly options: SecretsServiceOptions) {
    this.logger = options.logger ?? console;
    this.git = options.git ?? new GitService();
    this.now = options.now ?? Date.now;
  }

  async load(): Promise<void> {
    this.data = createDefaultSecretsFile();
    this.blockedReason = null;
    let text: string;
    try {
      text = await readFile(this.options.file, "utf8");
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code;
      if (code === "ENOENT") return;
      this.block(`secrets.json could not be read (${code ?? "unknown error"})`);
      return;
    }
    let raw: unknown;
    try {
      raw = JSON.parse(text);
    } catch {
      raw = undefined;
    }
    // A newer build's file (another version): never moved aside or written over — read-only until it is back.
    const version = raw !== null && typeof raw === "object" && !Array.isArray(raw) ? (raw as { version?: unknown }).version : undefined;
    if (typeof version === "number" && version !== 1) {
      this.block(`secrets.json is version ${version}, which this build cannot read`);
      return;
    }
    try {
      this.data = parseSecretsFile(JSON.parse(text));
    } catch (error) {
      // A JSON parse error names a position only: it never quotes a value.
      const detail = error instanceof SyntaxError ? "not JSON" : error instanceof Error ? error.message : "invalid";
      const aside = `${this.options.file}.corrupt-${new Date(this.now()).toISOString().replace(/[:.]/g, "-")}`;
      try {
        await rename(this.options.file, aside);
      } catch (moveError) {
        const code = (moveError as NodeJS.ErrnoException)?.code;
        this.block(`secrets.json is unreadable (${detail}) and could not be moved aside (${code ?? "unknown error"})`);
        return;
      }
      this.data = createDefaultSecretsFile();
      this.logger.warn(`secrets.json is unreadable (${detail}); moved it to ${aside} and started with no secrets.`);
      return;
    }
    if (this.data.rejected.length > 0) {
      this.logger.warn(`secrets.json: ${this.data.rejected.length} secret(s) this build cannot read are not listed; they stay in the file untouched.`);
    }
  }

  /** Why changes are refused this run, or null. */
  get blocked(): string | null {
    return this.blockedReason;
  }

  /** Waits for every write started so far. Never rejects. */
  async flush(): Promise<void> {
    await this.queue.catch(() => undefined);
  }

  private serial<T>(run: () => Promise<T>): Promise<T> {
    const next = this.queue.then(run, run);
    this.queue = next.catch(() => undefined);
    return next;
  }

  // -------------------------------------------------------------------------
  // Reads
  // -------------------------------------------------------------------------

  /** The project's secrets (its folder's and its repo's) and the global ones; without a project, the global ones. */
  async list(projectPath: unknown): Promise<SecretsListResponse> {
    const project = projectPath === undefined || projectPath === null || projectPath === "" ? null : await this.resolveProjectPath(projectPath);
    const repoKey = await this.repositoryKey(project);
    const secrets = this.data.secrets
      .filter((secret) => secret.projectPath === null || (project !== null && this.applies(secret, project, repoKey)))
      .map((secret) => this.summary(secret))
      .sort((a, b) => (a.projectPath === null) === (b.projectPath === null) ? (a.name < b.name ? -1 : a.name > b.name ? 1 : 0) : a.projectPath === null ? 1 : -1);
    return { secrets, ...(repoKey !== null ? { projectRepoKey: repoKey } : {}) };
  }

  /**
   * The secrets `names` resolve to for a run in `projectPath` (null: a caller with no project, the
   * global ones only): the project's own first (its folder's, then its repo's), else the global one.
   * 404 `SECRET_NOT_FOUND` naming every name that resolves to none.
   */
  async resolveForRun(names: readonly string[], projectPath: string | null): Promise<ResolvedRunSecrets> {
    const project = projectPath === null ? null : await this.resolveProjectPath(projectPath).catch(() => null);
    const repoKey = await this.repositoryKey(project);
    const secrets: StoredSecret[] = [];
    const values: Record<string, string> = Object.create(null) as Record<string, string>;
    const missing: string[] = [];
    for (const name of names) {
      const candidates = this.data.secrets.filter((secret) => secret.name === name);
      const found =
        (project !== null ? candidates.find((secret) => secret.projectPath === project) : undefined) ??
        (project !== null && repoKey !== null ? candidates.find((secret) => secret.projectPath !== null && secret.repoKey === repoKey) : undefined) ??
        candidates.find((secret) => secret.projectPath === null);
      if (!found) missing.push(name);
      else if (!secrets.includes(found)) {
        secrets.push(found);
        values[name] = found.value;
      }
    }
    if (missing.length > 0) {
      throw new SecretsError(
        404,
        "SECRET_NOT_FOUND",
        `No secret named ${missing.map((name) => excerpt(name, 70)).join(", ")} for this project or global. list_secrets shows the names; the owner adds secrets in the Secrets panel.`
      );
    }
    return { secrets, values };
  }

  /** Whether every secret has an allowed command that lets `run` go without a card (`secretAllowedCommandAllows`). */
  allows(secrets: readonly StoredSecret[], run: SecretRunShape): boolean {
    return (
      secrets.length > 0 &&
      secrets.every((secret) => {
        const viaRepo = secret.projectPath !== null && secret.projectPath !== run.projectPath;
        return secret.allowed.some((entry) => secretAllowedCommandAllows(this.allowedSummary(entry), run, viaRepo));
      })
    );
  }

  /** The summary of one secret (by id), or undefined. */
  get(id: string): SecretSummary | undefined {
    const secret = this.data.secrets.find((entry) => entry.id === id);
    return secret ? this.summary(secret) : undefined;
  }

  // -------------------------------------------------------------------------
  // Changes (the owner)
  // -------------------------------------------------------------------------

  async create(body: unknown, principal: CallerPrincipal): Promise<SecretSummary> {
    return this.serial(async () => {
      this.requireOwner(principal);
      this.requireWritable();
      const fields = fieldsOf(body);
      const name = checkName(fields.name);
      const value = checkValue(fields.value);
      const projectPath = fields.projectPath === undefined || fields.projectPath === null ? null : await this.resolveProjectPath(fields.projectPath);
      const repoKey = await this.repositoryKey(projectPath);
      if (this.data.secrets.length + this.data.rejected.length >= SECRETS_MAX) {
        throw new SecretsError(409, "SECRETS_FULL", `There are ${SECRETS_MAX} secrets already; delete one first.`);
      }
      this.requireFreeName(name, projectPath, repoKey, null);
      const at = new Date(this.now()).toISOString();
      const secret: StoredSecret = { id: newId("sec"), name, projectPath, ...(repoKey !== null ? { repoKey } : { repoKey: null }), value, createdAt: at, updatedAt: at, allowed: [] };
      const next = cloneFile(this.data);
      next.secrets.push(secret);
      await this.commit(next, { id: secret.id });
      return this.summary(secret);
    });
  }

  async update(id: string, body: unknown, principal: CallerPrincipal): Promise<SecretSummary> {
    return this.serial(async () => {
      this.requireOwner(principal);
      this.requireWritable();
      const fields = fieldsOf(body);
      if (fields.name === undefined && fields.value === undefined) throw invalid("Send a new name, a new value, or both.");
      const next = cloneFile(this.data);
      const secret = this.find(next, id);
      if (fields.name !== undefined) {
        const name = checkName(fields.name);
        if (name !== secret.name) this.requireFreeName(name, secret.projectPath, secret.repoKey ?? null, secret.id);
        secret.name = name;
      }
      if (fields.value !== undefined) secret.value = checkValue(fields.value);
      secret.updatedAt = new Date(this.now()).toISOString();
      await this.commit(next, { id });
      return this.summary(secret);
    });
  }

  async remove(id: string, principal: CallerPrincipal): Promise<void> {
    return this.serial(async () => {
      this.requireOwner(principal);
      this.requireWritable();
      const next = cloneFile(this.data);
      const secret = this.find(next, id);
      next.secrets = next.secrets.filter((entry) => entry !== secret);
      await this.commit(next, { id, deleted: true });
    });
  }

  async addAllowed(id: string, body: unknown, principal: CallerPrincipal): Promise<SecretSummary> {
    return this.serial(async () => {
      this.requireOwner(principal);
      this.requireWritable();
      const fields = fieldsOf(body);
      const command = checkCommand(fields.command);
      const machineId = checkMachineId(fields.machineId);
      const cwd = checkCwd(fields.cwd);
      const envNames = checkEnvNames(fields.envNames);
      const next = cloneFile(this.data);
      const secret = this.find(next, id);
      const same = secret.allowed.some(
        (entry) => entry.exact !== true && entry.projectPath === undefined && entry.machineId === machineId && entry.command === command && (entry.cwd ?? null) === cwd && sameNames(entry.envNames ?? [], envNames)
      );
      if (!same) {
        this.requireRoomForCommand(secret);
        secret.allowed.push({ id: newId("cmd"), command, machineId, cwd, envNames, createdAt: new Date(this.now()).toISOString(), source: "user" });
        await this.commit(next, { id });
      }
      return this.summary(secret);
    });
  }

  async updateAllowed(id: string, entryId: string, body: unknown, principal: CallerPrincipal): Promise<SecretSummary> {
    return this.serial(async () => {
      this.requireOwner(principal);
      this.requireWritable();
      const fields = fieldsOf(body);
      if (fields.command === undefined && fields.machineId === undefined && fields.cwd === undefined && fields.envNames === undefined) {
        throw invalid("Send a new command, machine, directory or variables.");
      }
      const next = cloneFile(this.data);
      const secret = this.find(next, id);
      const entry = this.findAllowed(secret, entryId);
      const before = { command: entry.command, cwd: entry.cwd ?? null };
      if (fields.command !== undefined) entry.command = checkCommand(fields.command);
      if (fields.machineId !== undefined) entry.machineId = checkMachineId(fields.machineId);
      if (fields.cwd !== undefined) entry.cwd = checkCwd(fields.cwd);
      if (fields.envNames !== undefined) entry.envNames = checkEnvNames(fields.envNames);
      entry.source = "user";
      // A remembered entry stays literal until the owner rewrites its command or directory: only
      // then is a `*` in them the owner's own pattern.
      if (entry.command !== before.command || (entry.cwd ?? null) !== before.cwd) delete entry.exact;
      await this.commit(next, { id });
      return this.summary(secret);
    });
  }

  async removeAllowed(id: string, entryId: string, principal: CallerPrincipal): Promise<SecretSummary> {
    return this.serial(async () => {
      this.requireOwner(principal);
      this.requireWritable();
      const next = cloneFile(this.data);
      const secret = this.find(next, id);
      const entry = this.findAllowed(secret, entryId);
      secret.allowed = secret.allowed.filter((item) => item !== entry);
      await this.commit(next, { id });
      return this.summary(secret);
    });
  }

  // -------------------------------------------------------------------------
  // Changes (the run engine)
  // -------------------------------------------------------------------------

  /**
   * "Always allow" on an approval card the owner answered: exactly this run (its command, machine,
   * directory and plain variable names, all literal) becomes an allowed command of each secret —
   * pinned to the run's project folder for a secret that reached it through its repo. One that is
   * already there is left as it is. Only the daemon-internal approved-run port calls this.
   * Answers whether it is kept for every secret (false: the plugin is off, the store is read-only or
   * failed to save, or a secret is at its limit).
   */
  async rememberCommand(secretIds: readonly string[], run: SecretRunShape): Promise<boolean> {
    return this.serial(async () => {
      if (this.blockedReason !== null || !this.options.enabled()) return false;
      const command = normalizeSecretCommand(run.command);
      const envNames = [...new Set(run.envNames)];
      const next = cloneFile(this.data);
      const changed: string[] = [];
      let all = true;
      for (const id of secretIds) {
        const secret = next.secrets.find((entry) => entry.id === id);
        if (!secret) {
          all = false;
          continue;
        }
        const pin = secret.projectPath !== null && secret.projectPath !== run.projectPath && run.projectPath !== null ? run.projectPath : undefined;
        // Already allowed by an entry (the owner's pattern, or a remembered run with more variables): nothing to add.
        const viaRepo = secret.projectPath !== null && secret.projectPath !== run.projectPath;
        if (secret.allowed.some((entry) => secretAllowedCommandAllows(this.allowedSummary(entry), run, viaRepo))) continue;
        if (secret.allowed.length + (secret.allowedRejected?.length ?? 0) >= SECRET_ALLOWED_COMMANDS_MAX) {
          this.logger.warn(`secrets: ${secret.name} has ${SECRET_ALLOWED_COMMANDS_MAX} allowed commands already; "Always allow" was not kept for it.`);
          all = false;
          continue;
        }
        secret.allowed.push({
          id: newId("cmd"),
          command,
          machineId: run.machineId,
          cwd: run.cwd,
          envNames,
          exact: true,
          ...(pin !== undefined ? { projectPath: pin } : {}),
          createdAt: new Date(this.now()).toISOString(),
          source: "card"
        });
        changed.push(id);
      }
      if (changed.length === 0) return all;
      try {
        await this.commit(next, ...changed.map((id) => ({ id })));
      } catch {
        return false;
      }
      return all;
    });
  }

  /** Stamp `lastUsedAt` on the allowed commands that let `run` go. Never throws. */
  async markUsed(secretIds: readonly string[], run: SecretRunShape): Promise<void> {
    return this.serial(async () => {
      if (this.blockedReason !== null) return;
      const next = cloneFile(this.data);
      const at = new Date(this.now()).toISOString();
      const changed: string[] = [];
      for (const id of secretIds) {
        const secret = next.secrets.find((entry) => entry.id === id);
        if (!secret) continue;
        const viaRepo = secret.projectPath !== null && secret.projectPath !== run.projectPath;
        let used = false;
        for (const entry of secret.allowed) {
          if (secretAllowedCommandAllows(this.allowedSummary(entry), run, viaRepo)) {
            entry.lastUsedAt = at;
            used = true;
          }
        }
        if (used) changed.push(id);
      }
      if (changed.length === 0) return;
      await this.commit(next, ...changed.map((id) => ({ id }))).catch(() => undefined);
    });
  }

  // -------------------------------------------------------------------------
  // Internals
  // -------------------------------------------------------------------------

  private summary(secret: StoredSecret): SecretSummary {
    return {
      id: secret.id,
      name: secret.name,
      projectPath: secret.projectPath,
      repoKey: secret.repoKey ?? null,
      createdAt: secret.createdAt,
      updatedAt: secret.updatedAt,
      ...(secret.value.length < SECRET_MIN_MASKED_LENGTH ? { short: true as const } : {}),
      allowed: secret.allowed.map((entry) => this.allowedSummary(entry))
    };
  }

  private allowedSummary(entry: StoredSecretAllowedCommand): SecretAllowedCommand {
    const machineName = entry.machineId === null ? undefined : this.options.machineName?.(entry.machineId);
    return {
      id: entry.id,
      command: entry.command,
      machineId: entry.machineId,
      ...(machineName !== undefined ? { machineName } : {}),
      cwd: entry.cwd ?? null,
      envNames: [...(entry.envNames ?? [])],
      ...(entry.exact === true ? { exact: true as const } : {}),
      ...(entry.projectPath !== undefined ? { projectPath: entry.projectPath } : {}),
      createdAt: entry.createdAt,
      source: entry.source === "card" ? "card" : "user",
      ...(entry.lastUsedAt !== undefined ? { lastUsedAt: entry.lastUsedAt } : {})
    };
  }

  /** Whether a project secret applies to `project` (its folder, or a clone of its repo). */
  private applies(secret: StoredSecret, project: string, repoKey: string | null): boolean {
    return secret.projectPath === project || (!!secret.repoKey && secret.repoKey === repoKey);
  }

  private requireFreeName(name: string, projectPath: string | null, repoKey: string | null, except: string | null): void {
    const taken = this.data.secrets.some((secret) => {
      if (secret.id === except || secret.name !== name) return false;
      if (projectPath === null) return secret.projectPath === null;
      if (secret.projectPath === null) return false;
      return secret.projectPath === projectPath || (repoKey !== null && secret.repoKey === repoKey) || secretScopeKey(secret) === secretScopeKey({ projectPath, repoKey });
    });
    if (taken) {
      throw new SecretsError(409, "SECRET_EXISTS", `There is already a ${projectPath === null ? "global" : "project"} secret named ${name}. Replace its value instead.`);
    }
  }

  private requireRoomForCommand(secret: StoredSecret): void {
    if (secret.allowed.length + (secret.allowedRejected?.length ?? 0) >= SECRET_ALLOWED_COMMANDS_MAX) {
      throw new SecretsError(409, "SECRETS_FULL", `A secret allows at most ${SECRET_ALLOWED_COMMANDS_MAX} commands; remove one first.`);
    }
  }

  private find(file: SecretsFile, id: string): StoredSecret {
    const secret = SECRET_ID_PATTERN.test(id) ? file.secrets.find((entry) => entry.id === id) : undefined;
    if (!secret) throw new SecretsError(404, "SECRET_NOT_FOUND", "No such secret (it may have been deleted).");
    return secret;
  }

  private findAllowed(secret: StoredSecret, entryId: string): StoredSecretAllowedCommand {
    const entry = SECRET_ALLOWED_ID_PATTERN.test(entryId) ? secret.allowed.find((item) => item.id === entryId) : undefined;
    if (!entry) throw new SecretsError(404, "SECRET_NOT_FOUND", "No such allowed command (it may have been removed).");
    return entry;
  }

  private requireOwner(principal: CallerPrincipal): void {
    if (principal.kind !== "user") throw new SecretsError(403, "OWNER_ONLY", OWNER_ONLY);
  }

  private requireWritable(): void {
    if (!this.options.enabled()) {
      throw new SecretsError(409, "SECRETS_DISABLED", "Secrets management is off. Turn it on in Settings → Plugins.");
    }
    if (this.blockedReason !== null) {
      throw new SecretsError(503, "SECRETS_UNAVAILABLE", `Secrets are read-only: ${this.blockedReason}. Nothing is saved until the file is fixed and Orquester restarts.`);
    }
  }

  private block(reason: string): void {
    this.blockedReason = reason;
    this.logger.error(`${reason}. Secrets are read-only until it is fixed and Orquester restarts.`);
  }

  /** Persist `next` (inside {@link serial}), then make it the live data and tell clients. A failed write changes nothing. */
  private async commit(next: SecretsFile, ...changes: SecretsChangedPayload[]): Promise<void> {
    if (this.blockedReason !== null) throw new SecretsError(503, "SECRETS_UNAVAILABLE", `Secrets are read-only: ${this.blockedReason}.`);
    try {
      await writeFileAtomic(this.options.file, `${JSON.stringify(serializeSecretsFile(next), null, 2)}\n`, 0o600, false);
      await chmod(this.options.file, 0o600);
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code;
      this.logger.error(`Failed to save secrets (${code ?? "unknown error"})`);
      throw new SecretsError(500, "SECRETS_ERROR", "The secrets could not be saved; nothing changed.");
    }
    this.data = next;
    for (const change of changes) {
      try {
        this.options.publish?.(change);
      } catch {
        // A client update is best effort.
      }
    }
  }

  /**
   * The stored form of a secret's project, as saved prompts store theirs: exactly
   * `<workspacesDir>/<workspace>/<project>`, realpath'd inside the sandbox root, an existing
   * directory; spelled as `ProjectSummary.path` (the raw join, symlinks not resolved).
   */
  async resolveProjectPath(value: unknown): Promise<string> {
    if (typeof value !== "string" || value.length === 0 || !isAbsolute(value)) {
      throw invalid("projectPath must be an absolute project directory, or null for a global secret.");
    }
    const workspacesDir = this.options.workspacesDir();
    const described = describeProjectPath(workspacesDir, value);
    if (!described) throw invalid(`projectPath must be a project directory, <workspaces>/<workspace>/<project>: ${excerpt(value)}`);
    const path = join(workspacesDir, described.workspace, described.name);
    try {
      await assertInsideFsRoot(this.options.fsRoot(), path);
    } catch {
      throw invalid(`projectPath is outside the sandbox: ${excerpt(value)}`);
    }
    let isDirectory = false;
    try {
      isDirectory = (await stat(path)).isDirectory();
    } catch {
      // Missing or unreadable: not a project.
    }
    if (!isDirectory) throw invalid(`projectPath is not an existing directory: ${excerpt(value)}`);
    return path;
  }

  /** The project's repo identity: only a project that IS its repository's top level has one (as saved prompts). */
  private async repositoryKey(project: string | null): Promise<string | null> {
    if (project === null) return null;
    try {
      const top = await this.git.topLevel(project);
      if (top === null) return null;
      const [topReal, projectReal] = await Promise.all([realpath(top), realpath(project)]);
      if (topReal !== projectReal) return null;
      const remote = await this.git.remoteUrl(project);
      return remote === null ? null : repoKeyOf(remote);
    } catch {
      return null;
    }
  }
}

/** A refusal as the routes answer it; anything unexpected is a fixed 500 (its own message only logged by name). */
export function toSecretsError(error: unknown): SecretsError {
  return error instanceof SecretsError ? error : new SecretsError(500, "SECRETS_ERROR", "Something went wrong with secrets; nothing changed.");
}
