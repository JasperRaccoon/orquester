// secrets.json — the Secrets management plugin's named secrets (global or per project, like saved
// prompts), each with the commands the owner allowed to receive it. Values are host-only: nothing
// here is sent to a client as-is (the daemon's summaries carry names, scopes and allowed commands).
//
// Tolerance (AGENTS.md), the saved-prompts pattern: every object is `passthrough`, so a field a
// newer build added survives this build's rewrite; a record this build cannot read (a hand edit, a
// newer shape, a repeated id or a second secret of one name in one scope) is kept VERBATIM in
// `rejected` and written back unchanged; an allowed command it cannot read stays in its secret's
// `allowedRejected`. The outer shape THROWS, so the daemon moves the file aside rather than writing
// an empty store over it.
//
// **Any change to an existing field's TYPE or MEANING must bump the file `version`.**

import { z } from "zod";
import { nullProtoRecord } from "./workflows.ts";

export const SECRETS_STORE_VERSION = 1;

/** An environment variable name: what a command receives the value as. */
export const SECRET_NAME_PATTERN = /^[A-Z_][A-Z0-9_]{0,127}$/;
/** UTF-8 bytes of one value. */
export const SECRET_MAX_VALUE_BYTES = 64 * 1024;
/** Every scope together. */
export const SECRETS_MAX = 500;
/** Allowed commands per secret. */
export const SECRET_ALLOWED_COMMANDS_MAX = 50;
/** Characters of one allowed command (and of a command a run is asked for). */
export const SECRET_COMMAND_MAX_CHARS = 8_000;

export const SECRET_ID_PATTERN = /^sec_[A-Za-z0-9_-]{8,64}$/;
export const SECRET_ALLOWED_ID_PATTERN = /^cmd_[A-Za-z0-9_-]{8,64}$/;

const isoTime = z.string().datetime({ offset: true });

/**
 * One command the owner allowed to receive the secret: run on `machineId` (null: the Orquester
 * host) with exactly this command line, or — with `*` in it — any command the pattern matches
 * (`secretCommandMatches`, `@orquester/api`).
 */
export const storedSecretAllowedCommandSchema = z
  .object({
    id: z.string().regex(SECRET_ALLOWED_ID_PATTERN),
    command: z.string().min(1).max(SECRET_COMMAND_MAX_CHARS),
    machineId: z.string().min(1).max(200).nullable(),
    /** The directory it runs in; null or absent = the target's default. */
    cwd: z.string().min(1).max(4096).nullable().optional(),
    /** Plain variables a run of it may set; absent = none. */
    envNames: z.array(z.string().min(1).max(128)).max(100).optional(),
    /** `command` and `cwd` are literal (remembered from a card). */
    exact: z.boolean().optional(),
    /** Only from this project folder. */
    projectPath: z.string().min(1).optional(),
    createdAt: isoTime,
    /** `card`: added by "Always allow" on an approval card; `user`: typed in the Secrets panel. */
    source: z.string().max(32).optional(),
    lastUsedAt: isoTime.optional()
  })
  .passthrough();
export type StoredSecretAllowedCommand = z.infer<typeof storedSecretAllowedCommandSchema>;

const storedSecretShape = z
  .object({
    id: z.string().regex(SECRET_ID_PATTERN),
    name: z.string().regex(SECRET_NAME_PATTERN),
    /** `null` = global; else the project directory it was created in. */
    projectPath: z.string().min(1).nullable(),
    /** Canonical Git origin identity: the secret also applies to other clones of that repo. */
    repoKey: z.string().min(1).nullable().optional(),
    value: z.string(),
    createdAt: isoTime,
    updatedAt: isoTime,
    allowed: z.array(z.unknown()).default([])
  })
  .passthrough();

export interface StoredSecret {
  id: string;
  name: string;
  projectPath: string | null;
  repoKey?: string | null;
  value: string;
  createdAt: string;
  updatedAt: string;
  /** Fields a newer build wrote: kept and written back. */
  [extra: string]: unknown;
  allowed: StoredSecretAllowedCommand[];
  /** Allowed commands this build could not read, written back verbatim. */
  allowedRejected?: unknown[];
}

export interface SecretsFile {
  version: 1;
  secrets: StoredSecret[];
  /** Records this build could not read, verbatim. */
  rejected: unknown[];
  /** Unknown top-level keys, verbatim. */
  extra: Record<string, unknown>;
}

export function createDefaultSecretsFile(): SecretsFile {
  return { version: 1, secrets: [], rejected: [], extra: nullProtoRecord() };
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

/** The key two secrets of one name may not share: their scope. */
export function secretScopeKey(secret: { projectPath: string | null; repoKey?: string | null }): string {
  if (secret.projectPath === null) return "global";
  return secret.repoKey ? `repo:${secret.repoKey}` : `path:${secret.projectPath}`;
}

/** Throws on a foreign version or shape (the daemon moves the file aside); tolerant per record. */
export function parseSecretsFile(raw: unknown): SecretsFile {
  if (!isPlainRecord(raw)) throw new Error("Not a version-1 secrets file");
  const version = raw.version === undefined ? 1 : raw.version;
  if (version !== 1) throw new Error("Not a version-1 secrets file");
  if (raw.secrets !== undefined && !Array.isArray(raw.secrets)) throw new Error("Not a version-1 secrets file");
  const file = createDefaultSecretsFile();
  const ids = new Set<string>();
  const scoped = new Set<string>();
  for (const entry of (raw.secrets as unknown[] | undefined) ?? []) {
    const parsed = storedSecretShape.safeParse(entry);
    if (!parsed.success || ids.has(parsed.data.id)) {
      file.rejected.push(entry);
      continue;
    }
    const scopeKey = `${parsed.data.name}\u0000${secretScopeKey(parsed.data)}`;
    if (scoped.has(scopeKey)) {
      file.rejected.push(entry);
      continue;
    }
    ids.add(parsed.data.id);
    scoped.add(scopeKey);
    const allowed: StoredSecretAllowedCommand[] = [];
    const allowedRejected: unknown[] = [];
    const allowedIds = new Set<string>();
    for (const item of parsed.data.allowed) {
      const command = storedSecretAllowedCommandSchema.safeParse(item);
      if (command.success && !allowedIds.has(command.data.id)) {
        allowedIds.add(command.data.id);
        allowed.push(command.data);
      } else {
        allowedRejected.push(item);
      }
    }
    file.secrets.push({ ...parsed.data, allowed, ...(allowedRejected.length > 0 ? { allowedRejected } : {}) });
  }
  for (const [key, value] of Object.entries(raw)) {
    if (key !== "version" && key !== "secrets") file.extra[key] = value;
  }
  return file;
}

/** The file as written: the accepted records, then what this build could not read, verbatim. */
export function serializeSecretsFile(file: SecretsFile): Record<string, unknown> {
  const secrets: unknown[] = file.secrets.map(({ allowedRejected, ...secret }) => ({
    ...secret,
    allowed: [...secret.allowed, ...(allowedRejected ?? [])]
  }));
  return { ...file.extra, version: 1, secrets: [...secrets, ...file.rejected] };
}
