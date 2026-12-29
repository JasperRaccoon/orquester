/**
 * Agent Profiles — the CRUD service behind `routes.ts` (and, later, the MCP tools and the
 * preparation lifecycle). It maps the store's records to the wire shapes of `@orquester/api`
 * `session-profiles.ts` — masking every MCP secret value — and announces every change on
 * {@link SessionProfileService.events} (`publishSessionProfileEvents` puts them on `/events`).
 *
 * Serialization and the revision check live in the store (its per-profile queue), so every
 * writer shares them. Preparation state comes from the `prepareStatus` option, which the
 * preparation lifecycle supplies; without it every agent reads `not-prepared`.
 */

import { EventEmitter } from "node:events";
import { readFile } from "node:fs/promises";
import {
  SESSION_PROFILES_CHANNEL,
  SESSION_PROFILE_AGENTS,
  SESSION_PROFILE_ITEM_KINDS,
  type AddSessionProfilePluginRequest,
  type CopySessionProfileItemsRequest,
  type CreateSessionProfileRequest,
  type ImportSessionProfileFromGlobalRequest,
  type ImportSessionProfileResponse,
  type ProfileImportScanResponse,
  type SessionProfileGlobalSourceResponse,
  type SessionProfileImportResponse,
  type SessionProfilePluginSource,
  type TakeSessionProfileImportRequest,
  type DeleteSessionProfileResponse,
  type McpServerView,
  type SecretEntryView,
  type SessionProfileAgentId,
  type SessionProfileChangedPayload,
  type SessionProfileDeletedPayload,
  type SessionProfileDetail,
  type SessionProfileInstructionsResponse,
  type SessionProfileItem,
  type SessionProfileItemCount,
  type SessionProfileItemDetail,
  type SessionProfileItemDraft,
  type SessionProfileItemError,
  type SessionProfileItemKind,
  type SessionProfileListResponse,
  type SessionProfileMutationResponse,
  type SessionProfilePrepareStatus,
  type SessionProfilePrepareStatusResponse,
  type SessionProfileSummary,
  type UpdateSessionProfileRequest
} from "@orquester/api";
import type { Skill, SlashCommand } from "@orquester/api/agent-chat";
import { readSessionProfilePluginSource, type SessionProfileItemRecord, type SessionProfilePluginSourceRecord } from "@orquester/config";
import { parseMarkdownDocument } from "../agent-profile/infra/frontmatter.ts";
import { discoverClaudePluginSkills } from "../agent-host/adapters/claude/skills.ts";
import type { Broadcaster } from "../broadcaster.ts";
import { SessionProfileError, sessionProfileErrors } from "./errors.ts";
import type { SessionProfileImports, StoredImportResult } from "./imports.ts";
import { itemUnsupportedReason, resolveForAgent, resolveSessionProfileSettings, wireScope, type ResolvedAgentProfile } from "./resolve.ts";
import { isManaged, type ManagedProfileSpec, type SessionProfileStore, type StoredSessionProfile } from "./store.ts";

/** Answers each agent's preparation state of a profile's current revision (the lifecycle's job). */
export type SessionProfilePrepareStatusSource = (profile: {
  profileId: string;
  revision: string;
  updatedAt: string;
}) => SessionProfilePrepareStatus[];

export interface SessionProfileServiceOptions {
  store: SessionProfileStore;
  prepareStatus?: SessionProfilePrepareStatusSource;
  /** Import from Global, git / zip / md, copy, plugins, export and import (`imports.ts`); absent → those routes answer 503. */
  imports?: SessionProfileImports;
}

export interface SessionProfileServiceEvents {
  changed: [SessionProfileChangedPayload];
  deleted: [SessionProfileDeletedPayload];
}

const notPrepared: SessionProfilePrepareStatusSource = ({ updatedAt }) =>
  SESSION_PROFILE_AGENTS.map((agent) => ({ agent, state: "not-prepared", updatedAt }));

export class SessionProfileService {
  readonly events = new EventEmitter<SessionProfileServiceEvents>();
  private readonly store: SessionProfileStore;
  private readonly prepareStatusSource: SessionProfilePrepareStatusSource;
  private readonly imports: SessionProfileImports | undefined;

  constructor(options: SessionProfileServiceOptions) {
    this.store = options.store;
    this.prepareStatusSource = options.prepareStatus ?? notPrepared;
    this.imports = options.imports;
  }

  /** Prepares the store's root and sweeps leftovers of an interrupted write. */
  init(): Promise<void> {
    return this.store.init();
  }

  /** Every user profile; managed ones (`manifest.managed`) are never listed. */
  async list(): Promise<SessionProfileListResponse> {
    const { profiles, errors } = await this.store.list();
    return {
      profiles: profiles
        .filter((profile) => !isManaged(profile.manifest))
        .map((profile) => this.summary(profile))
        .sort((a, b) => a.name.localeCompare(b.name)),
      errors
    };
  }

  /** One user profile; a managed one answers 404 `PROFILE_NOT_FOUND` like a missing one. */
  async get(profileId: string): Promise<SessionProfileDetail> {
    const profile = await this.store.read(profileId);
    if (isManaged(profile.manifest)) throw sessionProfileErrors.notFound(profileId);
    return this.detail(profile);
  }

  /**
   * Creates or updates a managed profile (`SessionProfileStore.ensureManaged`) and, when it
   * changed, announces it on {@link events} so the preparation lifecycle (re)prepares it.
   * Answers the profile id and its revision.
   */
  async ensureManaged(spec: ManagedProfileSpec): Promise<{ profileId: string; revision: string; changed: boolean }> {
    const { profile, changed } = await this.store.ensureManaged(spec);
    const revision = String(profile.manifest.revision);
    if (changed) this.events.emit("changed", { profileId: profile.manifest.id, revision });
    return { profileId: profile.manifest.id, revision, changed };
  }

  async create(request: CreateSessionProfileRequest): Promise<SessionProfileDetail> {
    return this.changed(await this.store.create(request));
  }

  async update(profileId: string, request: UpdateSessionProfileRequest): Promise<SessionProfileDetail> {
    const { revision, ...patch } = request;
    return this.changed(await this.store.update(profileId, revision, patch));
  }

  /** `precondition` (the delete guard) runs in the store's delete step; a throw deletes nothing. */
  async remove(profileId: string, revision: string, options: { precondition?: () => void } = {}): Promise<DeleteSessionProfileResponse> {
    await this.store.delete(profileId, revision, options);
    this.events.emit("deleted", { profileId });
    return { profileId, deleted: true };
  }

  /** The name a deleted profile had (durable across restarts); `undefined` when unknown. Never rejects. */
  deletedName(profileId: string): Promise<string | undefined> {
    return this.store.deletedName(profileId);
  }

  async duplicate(profileId: string, name?: string): Promise<SessionProfileDetail> {
    return this.changed(await this.store.duplicate(profileId, name));
  }

  async readItem(profileId: string, itemId: string): Promise<SessionProfileItemDetail> {
    await this.assertUserProfile(profileId);
    const stored = await this.store.readItem(profileId, itemId);
    const item = toWireItem(stored.record, stored.cached === true, stored.missingSecrets);
    if (item === null) throw sessionProfileErrors.invalidItem(`Item "${itemId}" applies to no agent this build knows.`);
    switch (item.kind) {
      case "skill":
      case "command":
        return {
          kind: item.kind,
          item,
          document: stored.document ?? { frontmatter: {}, body: "" },
          ...(item.kind === "skill" ? { files: stored.files ?? [] } : {})
        };
      case "mcp":
        return { kind: "mcp", item, mcp: item.mcp };
      case "hook":
        return { kind: "hook", item, hook: item.hook };
      case "plugin":
        return { kind: "plugin", item, plugin: item.plugin };
    }
  }

  async createItem(profileId: string, revision: string, draft: SessionProfileItemDraft): Promise<SessionProfileMutationResponse> {
    const { profile, itemId } = await this.store.createItem(profileId, revision, draft);
    return { profile: this.changed(profile), itemId };
  }

  async updateItem(
    profileId: string,
    itemId: string,
    revision: string,
    draft: SessionProfileItemDraft
  ): Promise<SessionProfileMutationResponse> {
    return { profile: this.changed(await this.store.updateItem(profileId, itemId, revision, draft)), itemId };
  }

  async setItemEnabled(profileId: string, itemId: string, revision: string, enabled: boolean): Promise<SessionProfileMutationResponse> {
    return { profile: this.changed(await this.store.setItemEnabled(profileId, itemId, revision, enabled)), itemId };
  }

  async deleteItem(profileId: string, itemId: string, revision: string): Promise<SessionProfileMutationResponse> {
    return { profile: this.changed(await this.store.deleteItem(profileId, itemId, revision)) };
  }

  async readInstructions(profileId: string): Promise<SessionProfileInstructionsResponse> {
    await this.assertUserProfile(profileId);
    return this.store.readInstructions(profileId);
  }

  async writeInstructions(profileId: string, revision: string, text: string): Promise<SessionProfileDetail> {
    return this.changed(await this.store.writeInstructions(profileId, revision, text));
  }

  async prepareStatus(profileId: string): Promise<SessionProfilePrepareStatusResponse> {
    const { manifest } = await this.store.read(profileId);
    if (isManaged(manifest)) throw sessionProfileErrors.notFound(profileId);
    const revision = String(manifest.revision);
    return { profileId, revision, agents: this.prepareStatusSource({ profileId, revision, updatedAt: manifest.updatedAt }) };
  }

  // --- Filling a profile (`imports.ts`) -----------------------------------------------

  async globalSource(profileId: string, agent: SessionProfileAgentId): Promise<SessionProfileGlobalSourceResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return imports.globalSource(profileId, agent);
  }

  async importFromGlobal(profileId: string, request: ImportSessionProfileFromGlobalRequest): Promise<SessionProfileImportResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return this.imported(await imports.importFromGlobal(profileId, request));
  }

  async scanGit(profileId: string, url: string): Promise<ProfileImportScanResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return imports.scanGit(profileId, url);
  }

  /** `filePath` stays the caller's. */
  async scanUpload(profileId: string, name: string, filePath: string): Promise<ProfileImportScanResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return imports.scanUpload(profileId, name, filePath);
  }

  /** The refusals an upload gets before its body is read (no imports, no such profile). */
  async assertCanScanUpload(profileId: string): Promise<void> {
    this.requireImports();
    await this.assertUserProfile(profileId);
  }

  /** The refusals a profile import gets before its body is read. */
  assertCanImportProfile(): void {
    this.requireImports();
  }

  async takeScan(profileId: string, importId: string, request: TakeSessionProfileImportRequest): Promise<SessionProfileImportResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return this.imported(await imports.takeScan(profileId, importId, request));
  }

  async copyFrom(profileId: string, request: CopySessionProfileItemsRequest): Promise<SessionProfileImportResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    await this.assertUserProfile(request.fromProfileId);
    return this.imported(await imports.copyFrom(profileId, request));
  }

  async addPlugin(profileId: string, request: AddSessionProfilePluginRequest): Promise<SessionProfileImportResponse> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return this.imported(await imports.addPlugin(profileId, request));
  }

  /** The profile's portable `.zip` — no secret values (`export.ts`). */
  async exportProfile(profileId: string): Promise<{ fileName: string; data: Buffer }> {
    const imports = this.requireImports();
    await this.assertUserProfile(profileId);
    return imports.exportProfile(profileId);
  }

  /** A NEW profile from an export `.zip` at `filePath` (the caller's file). */
  async importProfile(name: string, filePath: string): Promise<ImportSessionProfileResponse> {
    const { profile, notes } = await this.requireImports().importProfile(name, filePath);
    return { profile: this.changed(profile), notes };
  }

  private imported(result: StoredImportResult): SessionProfileImportResponse {
    return { profile: this.changed(result.profile), itemIds: result.itemIds, notes: result.notes };
  }

  /** A user route on a managed profile (`manifest.managed`) answers 404, as for a missing one. */
  private async assertUserProfile(profileId: string): Promise<void> {
    const { manifest } = await this.store.read(profileId);
    if (isManaged(manifest)) throw sessionProfileErrors.notFound(profileId);
  }

  private requireImports(): SessionProfileImports {
    if (this.imports === undefined) throw new SessionProfileError(503, "IMPORTS_UNAVAILABLE", "Imports are not available in this daemon.");
    return this.imports;
  }

  /**
   * What `agent` gets from the profile now — WITH secret values: never return it from a route,
   * never log it.
   */
  async resolveForAgent(profileId: string, agent: SessionProfileAgentId): Promise<ResolvedAgentProfile> {
    return resolveForAgent(await this.store.readSource(profileId), agent);
  }

  /**
   * The composer's catalog for a profile chat of `agent` whose live session has not reported its
   * own (`GET …/catalog`, source `profile`): the profile's enabled, in-scope skills and commands
   * as the agent loads them — Codex runs a command as a skill; a Claude plugin's skills are
   * `plugin:skill` — plus the host's `/compact`. Never a Global item. Throws as
   * {@link resolveForAgent} does (`PROFILE_NOT_FOUND`, …).
   */
  async composerCatalog(profileId: string, agent: SessionProfileAgentId): Promise<{ slashCommands: SlashCommand[]; skills: Skill[] }> {
    const resolved = await this.resolveForAgent(profileId, agent);
    const described = (description: string | undefined) =>
      description !== undefined && description.trim().length > 0 ? { description: description.trim() } : {};
    const skills: Skill[] = resolved.skills.map((skill) => ({
      name: skill.name,
      path: skill.skillFile,
      enabled: true,
      scope: "profile",
      ...described(skill.description)
    }));
    const slashCommands: SlashCommand[] = [{ name: "compact", description: "Compact this conversation's context." }];
    for (const command of resolved.commands) {
      if (agent === "codex") {
        skills.push({ name: command.name, path: command.file, enabled: true, scope: "profile", ...described(command.description) });
        continue;
      }
      const hint = await commandArgumentHint(command.file);
      slashCommands.push({ name: command.name, ...described(command.description), ...(hint !== undefined ? { input: { hint } } : {}) });
    }
    if (agent === "claude" && resolved.plugins.length > 0) {
      // The profile's Claude plugins' skills, `plugin:skill` as the session loads them: the cache
      // dir is `plugins/<itemId>` like the prepared copy, so a plugin without a manifest name is
      // named by the same directory in both.
      const taken = new Set(skills.map((skill) => skill.name));
      const pluginSkills = await discoverClaudePluginSkills(resolved.plugins.map((plugin) => plugin.cacheDir)).catch(() => []);
      skills.push(...pluginSkills.filter((skill) => !taken.has(skill.name)));
    }
    return { slashCommands, skills };
  }

  private changed(profile: StoredSessionProfile): SessionProfileDetail {
    const detail = this.detail(profile);
    this.events.emit("changed", { profileId: detail.id, revision: detail.revision });
    return detail;
  }

  private summary(profile: StoredSessionProfile): SessionProfileSummary {
    const { manifest } = profile;
    const counts = Object.fromEntries(
      SESSION_PROFILE_ITEM_KINDS.map((kind) => [kind, { total: 0, enabled: 0 }])
    ) as Record<SessionProfileItemKind, SessionProfileItemCount>;
    for (const entry of profile.items) {
      if (!entry.ok) continue;
      const count = counts[entry.record.kind];
      count.total += 1;
      if (entry.record.enabled) count.enabled += 1;
    }
    const revision = String(manifest.revision);
    return {
      id: manifest.id,
      name: manifest.name,
      ...(manifest.icon !== undefined ? { icon: manifest.icon } : {}),
      description: manifest.description,
      revision,
      createdAt: manifest.createdAt,
      updatedAt: manifest.updatedAt,
      counts,
      hasInstructions: profile.hasInstructions,
      preparation: this.prepareStatusSource({ profileId: manifest.id, revision, updatedAt: manifest.updatedAt })
    };
  }

  private detail(profile: StoredSessionProfile): SessionProfileDetail {
    const items: SessionProfileItem[] = [];
    const itemErrors: SessionProfileItemError[] = [];
    for (const entry of profile.items) {
      if (!entry.ok) {
        itemErrors.push({ ...(entry.id ? { itemId: entry.id } : {}), message: entry.error });
        continue;
      }
      const item = toWireItem(entry.record, profile.cachedPlugins.has(entry.record.id), profile.missingSecrets.get(entry.record.id));
      if (item === null) itemErrors.push({ itemId: entry.record.id, message: "It applies to no agent this build knows." });
      else items.push(item);
    }
    return {
      ...this.summary(profile),
      settings: resolveSessionProfileSettings(profile.manifest.settings),
      items,
      itemErrors
    };
  }
}

/** A stored record as the wire shows it — secret values masked. `null` when its scope names no known agent. */
function toWireItem(record: SessionProfileItemRecord, cached: boolean, missingSecrets: readonly string[] = []): SessionProfileItem | null {
  const agents = wireScope(record.agents);
  if (agents === null) return null;
  const unsupported: { agent: SessionProfileAgentId; reason: string }[] = [];
  for (const agent of agents === "all" ? SESSION_PROFILE_AGENTS : agents) {
    const reason = itemUnsupportedReason(record, agent);
    if (reason !== null) unsupported.push({ agent, reason });
  }
  const base = {
    id: record.id,
    name: record.name,
    enabled: record.enabled,
    agents,
    ...(record.description !== undefined ? { description: record.description } : {}),
    ...(unsupported.length > 0 ? { unsupported } : {}),
    ...(record.createdAt !== undefined ? { createdAt: record.createdAt } : {}),
    ...(record.updatedAt !== undefined ? { updatedAt: record.updatedAt } : {})
  };
  switch (record.kind) {
    case "skill":
    case "command":
      return { ...base, kind: record.kind };
    case "mcp":
      return { ...base, kind: "mcp", mcp: mcpView(record, missingSecrets) };
    case "hook":
      return {
        ...base,
        kind: "hook",
        hook: {
          event: record.hook.event,
          ...(record.hook.matcher !== undefined ? { matcher: record.hook.matcher } : {}),
          command: record.hook.command,
          ...(record.hook.timeoutSec !== undefined ? { timeoutSec: record.hook.timeoutSec } : {})
        }
      };
    case "plugin":
      return {
        ...base,
        kind: "plugin",
        plugin: {
          name: record.name,
          ...(record.plugin.marketplace !== undefined ? { marketplace: record.plugin.marketplace } : {}),
          ...(record.plugin.version !== undefined ? { version: record.plugin.version } : {}),
          cached,
          ...pluginSourceView(readSessionProfilePluginSource(record.plugin.source))
        }
      };
  }
}

/** A stored plugin provenance with only its known fields; none when it does not read. */
function pluginSourceView(source: SessionProfilePluginSourceRecord | undefined): { source?: SessionProfilePluginSource } {
  if (source === undefined) return {};
  return {
    source: {
      type: source.type,
      ...(source.marketplace !== undefined ? { marketplace: source.marketplace } : {}),
      ...(source.commit !== undefined ? { commit: source.commit } : {}),
      ...(source.url !== undefined ? { url: source.url } : {}),
      ...(source.ref !== undefined ? { ref: source.ref } : {}),
      copiedAt: source.copiedAt
    }
  };
}

/** The MCP server with its env and header KEYS only (`{key, set: true}`, `missing` for one without a stored value): values never leave the store. */
function mcpView(record: Extract<SessionProfileItemRecord, { kind: "mcp" }>, missingSecrets: readonly string[]): McpServerView {
  const { mcp } = record;
  const entry = (key: string): SecretEntryView => ({ key, set: true, ...(missingSecrets.includes(key) ? { missing: true } : {}) });
  return {
    name: record.name,
    transport: mcp.transport,
    ...(mcp.command !== undefined ? { command: mcp.command } : {}),
    ...(mcp.args !== undefined ? { args: [...mcp.args] } : {}),
    ...(mcp.cwd !== undefined ? { cwd: mcp.cwd } : {}),
    ...(mcp.envKeys && mcp.envKeys.length > 0 ? { env: mcp.envKeys.map(entry) } : {}),
    ...(mcp.url !== undefined ? { url: mcp.url } : {}),
    ...(mcp.headerKeys && mcp.headerKeys.length > 0 ? { headers: mcp.headerKeys.map(entry) } : {}),
    ...(mcp.advanced !== undefined ? { advanced: { ...mcp.advanced } } : {}),
    // boxes: "Run in box".
    ...(mcp.runInBox === true ? { runInBox: true } : {})
  };
}

/** A command file's `argument-hint`, when it has one that reads. */
async function commandArgumentHint(file: string): Promise<string | undefined> {
  try {
    const hint = parseMarkdownDocument(await readFile(file, "utf8")).frontmatter["argument-hint"];
    return typeof hint === "string" && hint.trim().length > 0 ? hint.trim() : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Every change → the `/events` bus on {@link SESSION_PROFILES_CHANNEL}:
 * `sessionProfile.changed {profileId, revision}` and `sessionProfile.deleted {profileId}`.
 * (`sessionProfile.prepareStatus` is the preparation lifecycle's to publish.)
 */
export function publishSessionProfileEvents(service: SessionProfileService, broadcaster: Pick<Broadcaster, "publish">): void {
  service.events.on("changed", (payload) => broadcaster.publish(SESSION_PROFILES_CHANNEL, "sessionProfile.changed", payload));
  service.events.on("deleted", (payload) => broadcaster.publish(SESSION_PROFILES_CHANNEL, "sessionProfile.deleted", payload));
}
