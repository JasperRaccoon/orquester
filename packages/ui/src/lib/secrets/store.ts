/**
 * Secrets — this client's copy of the daemon's named secrets (`/api/secrets`), per listed scope:
 * a project's list (its secrets, its repo's, and the global ones) keyed by the project path, and
 * the global-only list keyed by "". Names, scopes and allowed commands only: the daemon never
 * sends a value, and a value typed here goes from the form to one request body and nowhere else.
 *
 * It converges on the daemon two ways:
 * - a **load** per list, by the panel while it shows (again whenever {@link SecretsState.revision}
 *   moves);
 * - `SECRETS_CHANNEL` **events** (routed here by the app store's `applyEvent`) and every mutation
 *   bump the revision, so every list on screen reloads; a mutation's answer is applied at once.
 *
 * Every payload is validated before it reaches state (a malformed secret is dropped, a malformed
 * allowed command is dropped from its secret). Per connection: `resetSecrets()` runs on a
 * connection switch and when the plugin turns off, and a load through a client of another
 * connection resets first. No React import (see `hooks.ts`).
 */

import { createStore } from "zustand/vanilla";

import {
  SECRETS_CHANGED,
  type AddSecretAllowedCommandRequest,
  type CreateSecretRequest,
  type EventMessage,
  type SecretAllowedCommand,
  type SecretResponse,
  type SecretSummary,
  type SecretsListResponse,
  type UpdateSecretAllowedCommandRequest,
  type UpdateSecretRequest
} from "@orquester/api";

/** The routes this store calls — `ApiClient` satisfies it; tests pass a fake. */
export interface SecretsApi {
  /** The connection the client talks to; a different id resets the store. */
  readonly connection?: { readonly id: string };
  listSecrets(projectPath: string | null, signal?: AbortSignal): Promise<SecretsListResponse>;
  createSecret(req: CreateSecretRequest): Promise<SecretResponse>;
  updateSecret(id: string, req: UpdateSecretRequest): Promise<SecretResponse>;
  deleteSecret(id: string): Promise<void>;
  addSecretAllowedCommand(id: string, req: AddSecretAllowedCommandRequest): Promise<SecretResponse>;
  updateSecretAllowedCommand(id: string, entryId: string, req: UpdateSecretAllowedCommandRequest): Promise<SecretResponse>;
  deleteSecretAllowedCommand(id: string, entryId: string): Promise<SecretResponse>;
}

/** One listed scope. */
export interface SecretsList {
  secrets: readonly SecretSummary[];
  /** The listed project's repo identity, when it has one. */
  projectRepoKey: string | null;
}

export interface SecretsState {
  /** Moves on every change event and mutation: lists on screen reload when it does. */
  revision: number;
  /** listKey(projectPath) → the scope's list. */
  lists: ReadonlyMap<string, SecretsList>;
}

const INITIAL: SecretsState = { revision: 0, lists: new Map() };

export const secretsStore = createStore<SecretsState>(() => INITIAL);

/** Bumped by a reset: an answer that started before it is dropped. */
let generation = 0;
let boundConnectionId: string | null = null;
/** Per list key, the newest load started: an older answer landing after it is dropped. */
const latestLoad = new Map<string, number>();
let loadSeq = 0;

/** The key a scope's list is held under: the project path, or "" for the global-only list. */
export function secretsListKey(projectPath: string | null): string {
  return projectPath ?? "";
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

const str = (value: unknown): value is string => typeof value === "string";

function sanitizeAllowedCommand(value: unknown): SecretAllowedCommand | null {
  if (!isRecord(value)) return null;
  const { id, command, machineId, machineName, cwd, envNames, exact, projectPath, createdAt, source, lastUsedAt } = value;
  if (!str(id) || id.length === 0 || !str(command) || command.length === 0 || !str(createdAt)) return null;
  if (machineId !== null && !str(machineId)) return null;
  return {
    id,
    command,
    machineId: machineId === null || machineId.length === 0 ? null : machineId,
    ...(str(machineName) && machineName.length > 0 ? { machineName } : {}),
    cwd: str(cwd) && cwd.length > 0 ? cwd : null,
    envNames: Array.isArray(envNames) ? envNames.filter((name): name is string => str(name) && name.length > 0) : [],
    ...(exact === true ? { exact: true as const } : {}),
    ...(str(projectPath) && projectPath.length > 0 ? { projectPath } : {}),
    createdAt,
    source: source === "card" ? "card" : "user",
    ...(str(lastUsedAt) && lastUsedAt.length > 0 ? { lastUsedAt } : {})
  };
}

/** A secret from untrusted JSON, or null when it does not read as one. Never carries a value. */
export function sanitizeSecretSummary(value: unknown): SecretSummary | null {
  if (!isRecord(value)) return null;
  const { id, name, projectPath, repoKey, createdAt, updatedAt, short, allowed } = value;
  if (!str(id) || id.length === 0 || !str(name) || name.length === 0 || !str(createdAt) || !str(updatedAt)) return null;
  if (projectPath !== null && !(str(projectPath) && projectPath.length > 0)) return null;
  return {
    id,
    name,
    projectPath,
    repoKey: str(repoKey) && repoKey.length > 0 ? repoKey : null,
    createdAt,
    updatedAt,
    ...(short === true ? { short: true as const } : {}),
    allowed: Array.isArray(allowed) ? allowed.flatMap((entry) => sanitizeAllowedCommand(entry) ?? []) : []
  };
}

/** A list answer from untrusted JSON; null when it is not one. */
export function sanitizeSecretsList(value: unknown): SecretsList | null {
  if (!isRecord(value) || !Array.isArray(value.secrets)) return null;
  const seen = new Set<string>();
  const secrets: SecretSummary[] = [];
  for (const entry of value.secrets) {
    const secret = sanitizeSecretSummary(entry);
    if (!secret || seen.has(secret.id)) continue;
    seen.add(secret.id);
    secrets.push(secret);
  }
  return { secrets, projectRepoKey: str(value.projectRepoKey) && value.projectRepoKey.length > 0 ? value.projectRepoKey : null };
}

function secretOf(answer: unknown): SecretSummary | null {
  return isRecord(answer) ? sanitizeSecretSummary(answer.secret) : null;
}

// ---------------------------------------------------------------------------
// Writes
// ---------------------------------------------------------------------------

function bind(api: SecretsApi): void {
  const id = api.connection?.id ?? null;
  if (id !== null && boundConnectionId !== null && id !== boundConnectionId) resetSecrets();
  if (id !== null) boundConnectionId = id;
}

/** Every list on screen reloads (a change event, a reconnect, a mutation). */
export function invalidateSecrets(): void {
  secretsStore.setState((state) => ({ ...state, revision: state.revision + 1 }));
}

/** `SECRETS_CHANNEL` events: something changed — reload. A foreign type is ignored. */
export function applySecretsEvent(event: Pick<EventMessage, "type" | "payload">): void {
  if (event.type !== SECRETS_CHANGED) return;
  invalidateSecrets();
}

/** Forget everything (a connection switch, the plugin turning off). */
export function resetSecrets(): void {
  generation += 1;
  boundConnectionId = null;
  latestLoad.clear();
  secretsStore.setState((state) => ({ revision: state.revision + 1, lists: new Map() }));
}

/** Put a secret's new summary in place in every list that holds it. */
function upsert(secret: SecretSummary): void {
  secretsStore.setState((state) => {
    let changed = false;
    const lists = new Map(state.lists);
    for (const [key, list] of state.lists) {
      const index = list.secrets.findIndex((entry) => entry.id === secret.id);
      if (index === -1) continue;
      const secrets = [...list.secrets];
      secrets[index] = secret;
      lists.set(key, { ...list, secrets });
      changed = true;
    }
    return changed ? { ...state, lists } : state;
  });
}

function removeEverywhere(id: string): void {
  secretsStore.setState((state) => {
    const lists = new Map(state.lists);
    for (const [key, list] of state.lists) {
      if (list.secrets.some((entry) => entry.id === id)) lists.set(key, { ...list, secrets: list.secrets.filter((entry) => entry.id !== id) });
    }
    return { ...state, lists };
  });
}

/** Load one scope's list; rejects with the request's error (the panel shows it). */
export async function loadSecrets(api: SecretsApi, projectPath: string | null, signal?: AbortSignal): Promise<void> {
  bind(api);
  const started = generation;
  const key = secretsListKey(projectPath);
  const seq = ++loadSeq;
  latestLoad.set(key, seq);
  const answer = sanitizeSecretsList(await api.listSecrets(projectPath, signal));
  if (generation !== started || signal?.aborted || latestLoad.get(key) !== seq) return;
  if (!answer) throw new Error("Orquester sent a list of secrets this app can't read.");
  secretsStore.setState((state) => {
    const lists = new Map(state.lists);
    lists.set(key, answer);
    return { ...state, lists };
  });
}

/** Apply a mutation's answer at once and have every list reload. */
function settle(answer: unknown): SecretSummary {
  const secret = secretOf(answer);
  invalidateSecrets();
  if (!secret) throw new Error("Orquester sent an answer this app can't read.");
  upsert(secret);
  return secret;
}

export async function createSecret(api: SecretsApi, req: CreateSecretRequest): Promise<SecretSummary> {
  bind(api);
  return settle(await api.createSecret(req));
}

export async function updateSecret(api: SecretsApi, id: string, req: UpdateSecretRequest): Promise<SecretSummary> {
  bind(api);
  return settle(await api.updateSecret(id, req));
}

export async function deleteSecret(api: SecretsApi, id: string): Promise<void> {
  bind(api);
  await api.deleteSecret(id);
  removeEverywhere(id);
  invalidateSecrets();
}

export async function addSecretAllowedCommand(api: SecretsApi, id: string, req: AddSecretAllowedCommandRequest): Promise<SecretSummary> {
  bind(api);
  return settle(await api.addSecretAllowedCommand(id, req));
}

export async function updateSecretAllowedCommand(
  api: SecretsApi,
  id: string,
  entryId: string,
  req: UpdateSecretAllowedCommandRequest
): Promise<SecretSummary> {
  bind(api);
  return settle(await api.updateSecretAllowedCommand(id, entryId, req));
}

export async function deleteSecretAllowedCommand(api: SecretsApi, id: string, entryId: string): Promise<SecretSummary> {
  bind(api);
  return settle(await api.deleteSecretAllowedCommand(id, entryId));
}
