/**
 * Agent host — agent CLIs in boxes.
 *
 * An agent chat whose project is a box runs its CLI IN the box and behaves
 * like a host chat. The adapters stay the owners of their protocols; what is
 * box-specific is here, behind two objects:
 *
 * - {@link AgentHostBoxes} — one per host (`AdapterContext.boxes`): the box
 *   connections, the token broker and sync clients, the Claude token restart
 *   policy, the turn-start mark and turn-end mirror, the checkpoint git runners.
 * - {@link BoxLaunch} — one per CLI start ({@link AgentHostBoxes.launch}):
 *   refuses the System account, waits for the box, syncs the CLI's config
 *   (and its transcript, on a resume), resolves — or installs — the CLI in
 *   the box, and then gives the adapter everything it needs to start it
 *   there: box paths, the box env, the remote spawn, brokered tokens, file
 *   writes into the box and the MCP bridge registrations.
 *
 * Module map: `launch-info.ts` (the launch field and path mapping),
 * `connections.ts`, `remote-child.ts` (the remote `ProviderChild`),
 * `claude-process.ts` (the SDK's `SpawnedProcess`), `box-env.ts`,
 * `box-tools.ts` (PATH, `command -v`, installs, `--version`),
 * `daemon-client.ts` (token + sync routes), `token-policy.ts`,
 * `mcp-plan.ts` / `mcp-bridge-registry.ts` (the bridge), and
 * `../checkpoints/box-git.ts`.
 */

import { createReadStream } from "node:fs";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

import type { SpawnedProcess, SpawnOptions } from "@anthropic-ai/claude-agent-sdk";
import type { AccountHome, AgentAdapterId } from "@orquester/api/agent-chat";
import type { BoxDetachedProcInfo, BoxPathMap, BoxSysInfo } from "@orquester/api";
import { agentAccountsDir, boxMcpSettingsPath, runInBoxServerNames, sessionProfileDir } from "@orquester/config";

import { credentialPath, grantFromCredentials, nodeCredentialFiles, type CredentialFiles } from "../../boxes/broker/credentials.ts";
import type { AgentTokenGrant, BoxConnection } from "../../boxes/contracts.ts";
import type { AdapterContext, AdapterLogger } from "../adapter.ts";
import type { HostThreadBox, HostThreadProfile } from "../host-protocol.ts";
import { createBoxGitRunner } from "../checkpoints/box-git.ts";
import type { GitRunner } from "../checkpoints/git.ts";
import { ACCOUNT_HOME_ENV_VAR } from "../support/env.ts";
import type { ProviderChild } from "../support/spawn.ts";
import { buildBoxProviderEnv, type BoxEnvResult } from "./box-env.ts";
import { boxLoginPath, ensureBoxAgentCli, probeBoxVersion } from "./box-tools.ts";
import { boxClaudeSpawner } from "./claude-process.ts";
import { BoxConnectionPool, type BoxConnector } from "./connections.ts";
import { BoxDaemonCallError, type BoxSyncClient, type BoxTokenSource } from "./daemon-client.ts";
import { BoxLaunchError, describeBoxFailure, isLinkDrop } from "./errors.ts";
import { mapHostValue } from "./launch-info.ts";
import {
  clearMcpBridgeEntries,
  MCP_BRIDGE_ENTRY_VERSION,
  removeMcpBridgeEntries,
  writeMcpBridgeEntry,
  newMcpBridgeServerId
} from "./mcp-bridge-registry.ts";
import { mcpBridgeArgv, planMcpBridges, type McpBridgePlan, type McpServerSpec } from "./mcp-plan.ts";
import { spawnBoxChild, type BoxProviderChild } from "./remote-child.ts";
import {
  BoxTokenTracker,
  BOX_TOKEN_MIN_VALID_SECONDS,
  BOX_TOKEN_REFUSAL_GRACE_MS,
  BOX_TOKEN_RENEW_MAX_DELAY_MS,
  BOX_TOKEN_RENEW_RETRY_MS
} from "./token-policy.ts";

export { BoxLaunchError } from "./errors.ts";
export type { BoxConnector } from "./connections.ts";

/** The agents whose box launches take a brokered token (OpenCode uses API-key providers). */
type TokenAgent = "claude" | "codex" | "grok";

function isTokenAgent(agent: AgentAdapterId): agent is TokenAgent {
  return agent === "claude" || agent === "codex" || agent === "grok";
}

/** How long a SIGKILLed leftover CLI may take to be reported gone before the start fails. */
const LEFTOVER_STOP_DEADLINE_MS = 15_000;

export interface BoxLaunchInput {
  threadId: string;
  agent: TokenAgent | "opencode";
  box: HostThreadBox;
  home: AccountHome;
  /** HOST path of the CLI's working directory. */
  cwd: string;
  profile?: HostThreadProfile;
  /**
   * HOST path of the directory the CLI reads its config and writes its transcripts in (the
   * account home; a Codex profile's prepared home). Default: `home.path`.
   */
  configRoot?: string;
  /** HOST paths of further config directories the CLI loads beside `configRoot`: synced, never holding transcripts. */
  extraConfigRoots?: readonly string[];
  /** The provider session this start resumes: its transcript is pushed into the box first. */
  resumeSessionRef?: string | null;
  /** False for a short-lived helper (a fork's process, a probe): no config sync. Default true. */
  sync?: boolean;
  signal?: AbortSignal;
  /** One line of progress for the chat's log (an install, a sync). */
  onProgress?: (message: string) => void;
}

/** The CLI configuration a launch's MCP servers came from. */
export interface BoxMcpBridgeResult extends McpBridgePlan {
  /** Ends caller-owned registrations (`owner: "caller"`); a no-op for the launch's own. */
  release: () => Promise<void>;
}

/**
 * One CLI start in a box. Created by {@link AgentHostBoxes.launch}; the adapter
 * closes it when the session ends ({@link close}).
 */
export class BoxLaunch {
  private readonly bridgeIds: string[] = [];
  private closed = false;
  private credentialWriter: ((grant: AgentTokenGrant) => Promise<void>) | null = null;
  private credentialWork: Promise<void> = Promise.resolve();
  /** The access token the login file in the box holds now, and when it was written. Never logged. */
  private credentialToken: string | null = null;
  private credentialWrittenAt = 0;
  /** An {@link adoptHostLogin} is queued and has not read the host's file yet. */
  private adoptQueued = false;
  /** The token {@link renewRejectedLogin} last asked the broker to replace. */
  private rejectedRenewal: string | null = null;
  /** Cancels the armed mid-turn renewal of the login file, if any. */
  private cancelCredentialTimer: (() => void) | null = null;

  constructor(
    private readonly host: AgentHostBoxesImpl,
    readonly input: BoxLaunchInput,
    readonly connection: BoxConnection,
    /** The box as the LIVE connection reports it (its sys and paths win over the persisted copy). */
    readonly box: HostThreadBox,
    /** Absolute BOX path of the agent CLI. */
    readonly bin: string,
    /** The box's login PATH (before the tooling prepend). */
    readonly boxPath: string,
    /** The managed account the CLI runs as ("" for OpenCode without one). */
    readonly accountId: string
  ) {}

  get threadId(): string {
    return this.input.threadId;
  }

  get sys(): BoxSysInfo {
    return this.box.sys;
  }

  get paths(): BoxPathMap {
    return this.box.paths;
  }

  /** A host path as the box knows it (identity on POSIX boxes). */
  toBox(hostPath: string): string {
    return mapHostValue(this.box.paths, hostPath);
  }

  /** The box env for a host-built env (`AdapterContext.buildEnv`). */
  env(hostEnv: Readonly<Record<string, string>>): BoxEnvResult {
    return buildBoxProviderEnv({ hostEnv, adapter: this.input.agent, box: this.box, boxPath: this.boxPath });
  }

  /**
   * The provider child, in the box. `detached` (agent CLIs) survives a dropped link and
   * reattaches; a short command does not. `command`/`cwd` are BOX paths, `env` box-shaped.
   */
  spawn(input: {
    command: string;
    args: readonly string[];
    env: Record<string, string>;
    envUnset?: readonly string[];
    cwd: string;
    killGraceMs?: number;
    detached?: boolean;
  }): BoxProviderChild {
    return spawnBoxChild({
      connection: this.connection,
      command: input.command,
      args: input.args,
      env: input.env,
      ...(input.envUnset !== undefined ? { envUnset: input.envUnset } : {}),
      cwd: input.cwd,
      ...(input.killGraceMs !== undefined ? { killGraceMs: input.killGraceMs } : {}),
      ...(input.detached === true ? { detach: { procId: this.host.newProcId(this.input) } } : {}),
      onNotice: (message) => this.host.logger.info(`box ${this.box.boxId}: ${message}`, { threadId: this.threadId })
    });
  }

  /**
   * A `spawnProviderChild`-shaped function for an adapter's short helpers (`--version`, a
   * history worker): host paths and env are mapped, nothing is detached.
   */
  spawnFn(envUnset: readonly string[] = []): (input: {
    command: string;
    args: readonly string[];
    env: Record<string, string>;
    cwd: string;
    killGraceMs?: number;
  }) => ProviderChild {
    return (input) =>
      this.spawn({
        command: this.toBox(input.command),
        args: input.args,
        env: input.env,
        envUnset,
        cwd: this.toBox(input.cwd),
        ...(input.killGraceMs !== undefined ? { killGraceMs: input.killGraceMs } : {})
      });
  }

  /** The Agent SDK's `spawnClaudeCodeProcess` for this launch. */
  claudeSpawner(stderr: (data: string) => void, envUnset: readonly string[] = []): (options: SpawnOptions) => SpawnedProcess {
    return boxClaudeSpawner({
      connection: this.connection,
      procId: () => this.host.newProcId(this.input),
      stderr,
      envUnset,
      onNotice: (message) => this.host.logger.info(`box ${this.box.boxId}: ${message}`, { threadId: this.threadId })
    });
  }

  /** `<bin> --version` in the box (first line), cached per box and binary. */
  version(envUnset: readonly string[] = []): Promise<string | null> {
    return this.host.cachedVersion(this.connection, this.bin, () =>
      probeBoxVersion(this.connection, { bin: this.bin, env: { PATH: this.boxPath }, envUnset })
    );
  }

  /** The error for a CLI below its minimum version, which is asked again on the next start: it may be updated in place. */
  versionRefused(message: string): BoxLaunchError {
    this.host.forgetVersion(this.connection, this.bin);
    return new BoxLaunchError("BOX_CLI_VERSION", message);
  }

  /**
   * A fresh access token for the launch's account — never a refresh token. Claude's
   * expiry is tracked for the restart-before-expiry policy. `rejectedAccessToken`: the token the
   * CLI was refused with, which the broker renews instead of answering again. Fails with a
   * {@link BoxLaunchError}.
   */
  async token(minValidSeconds = BOX_TOKEN_MIN_VALID_SECONDS, signal?: AbortSignal, rejectedAccessToken?: string): Promise<AgentTokenGrant> {
    const agent = this.input.agent;
    if (!isTokenAgent(agent)) {
      throw new BoxLaunchError("BOX_UNSUPPORTED", "This agent does not use Orquester-managed logins in a box.");
    }
    let grant: AgentTokenGrant;
    try {
      grant = await this.host.tokens.getToken(
        {
          boxId: this.box.boxId,
          agent,
          accountId: this.accountId,
          minValidSeconds,
          ...(rejectedAccessToken !== undefined ? { rejectedAccessToken } : {})
        },
        signal ?? this.input.signal
      );
    } catch (error) {
      const message = error instanceof BoxDaemonCallError ? error.message : describeBoxFailure(error);
      throw new BoxLaunchError("BOX_TOKEN_UNAVAILABLE", `Orquester could not hand the box a login for this account: ${message}`);
    }
    if (agent === "claude") this.host.tracker.note(this.threadId, grant.expiresAt);
    return grant;
  }

  /**
   * A login the CLI reads from a file in the box (Claude's refresh-token-free
   * `.credentials.json`): written now from a fresh grant, and rewritten by
   * {@link refreshCredentials} whenever the token runs short, by
   * {@link adoptHostLogin} whenever the account's login on this machine is renewed, and by
   * {@link renewRejectedLogin} when the provider refuses it.
   */
  async installCredentials(write: (grant: AgentTokenGrant) => Promise<void>): Promise<void> {
    const grant = await this.token();
    await write(grant);
    this.credentialToken = grant.accessToken;
    this.credentialWrittenAt = this.host.now();
    this.credentialWriter = write;
    this.host.credentialLaunches.set(this.threadId, this);
    this.armCredentialTimer();
    // Watched from now on; the one look right after covers a renewal since the grant above.
    this.host.watchHostLogin(this);
    void this.adoptHostLogin().catch((error: unknown) => {
      this.host.logger.warn(`box ${this.box.boxId}: could not compare the login of ${this.threadId} with this machine's`, error);
    });
  }

  /** Write `grant` into the box's login file and track it as the file's token. */
  private async writeGrant(write: (grant: AgentTokenGrant) => Promise<void>, grant: AgentTokenGrant): Promise<void> {
    await write(grant);
    this.credentialToken = grant.accessToken;
    this.credentialWrittenAt = this.host.now();
    this.armCredentialTimer();
  }

  /** Run `job` after the launch's earlier login work; a failure is the caller's, not the chain's. */
  private queueCredentialWork(job: () => Promise<void>): Promise<void> {
    const work = this.credentialWork.then(job);
    this.credentialWork = work.catch(() => undefined);
    return work;
  }

  /**
   * The account's login on this machine changed (`AgentHostBoxesImpl.watchHostLogin`). Renewing an
   * account's login REVOKES its previous access token at once — the one the box's file holds,
   * however long its expiry says it has left — whoever renews it: the daemon's refresher, the
   * broker for another box, or a host CLI. So a token there that differs from the box's is
   * fetched through the broker and written into the box right away. Coalesced: one queued look
   * at a time.
   */
  adoptHostLogin(): Promise<void> {
    if (this.credentialWriter === null || this.closed || this.adoptQueued) return this.credentialWork;
    this.adoptQueued = true;
    return this.queueCredentialWork(async () => {
      this.adoptQueued = false;
      const write = this.credentialWriter;
      if (this.closed || write === null) return;
      const hostToken = await this.host.hostLoginToken(this);
      // An unreadable file is one being rewritten: its last write brings another look.
      if (hostToken === null || hostToken === this.credentialToken) return;
      const grant = await this.token();
      if (grant.accessToken !== this.credentialToken) await this.writeGrant(write, grant);
    });
  }

  /**
   * The provider refused the box's token (a 401 the CLI reports while it retries): the broker is
   * asked for a login other than that token (`rejectedAccessToken`) and the file rewritten, so the
   * CLI — which re-reads the file after a 401 — retries with it. Once per refused token: a renewal
   * that brings the same token back (the broker's refresh cooldown) is not asked again, and one
   * that fails may be asked again by the next refusal. A refusal within
   * {@link BOX_TOKEN_REFUSAL_GRACE_MS} of the file's rewrite is the previous token's: nothing is
   * asked, so a token that just replaced a revoked one is not renewed (and revoked) in turn.
   */
  renewRejectedLogin(): Promise<void> {
    const write = this.credentialWriter;
    const rejected = this.credentialToken;
    if (write === null || this.closed || rejected === null || this.rejectedRenewal === rejected) return this.credentialWork;
    if (this.host.now() - this.credentialWrittenAt < BOX_TOKEN_REFUSAL_GRACE_MS) return this.credentialWork;
    this.rejectedRenewal = rejected;
    return this.queueCredentialWork(async () => {
      // Replaced meanwhile (a renewal of the host's login landed first): nothing left to renew.
      if (this.closed || this.credentialToken !== rejected) return;
      try {
        const grant = await this.token(BOX_TOKEN_MIN_VALID_SECONDS, undefined, rejected);
        if (grant.accessToken !== rejected) await this.writeGrant(write, grant);
      } catch (error) {
        if (this.rejectedRenewal === rejected) this.rejectedRenewal = null;
        throw error;
      }
    });
  }

  /**
   * The mid-turn renewal: a timer armed for the moment the token turns stale, so a turn that
   * runs past it (a long one, or one that started just before) gets a fresh login file too — the
   * between-turn renewals alone left such a turn to a 401. Each firing renews (or finds a
   * between-turn renewal already did) and re-arms for the token then current; a renewal that did
   * not land is retried a minute later. Never keeps the host alive; ends with {@link close}.
   */
  private armCredentialTimer(): void {
    this.cancelCredentialTimer?.();
    this.cancelCredentialTimer = null;
    if (this.closed || this.credentialWriter === null) return;
    const until = this.host.tracker.msUntilStale(this.threadId);
    if (until === null) return;
    const delay = Math.min(until < 0 ? BOX_TOKEN_RENEW_RETRY_MS : until + 1, BOX_TOKEN_RENEW_MAX_DELAY_MS);
    this.cancelCredentialTimer = this.host.schedule(() => {
      this.cancelCredentialTimer = null;
      void this.refreshCredentials()
        .catch((error: unknown) => {
          this.host.logger.warn(`box ${this.box.boxId}: the login of ${this.threadId} could not be renewed during its turn`, error);
        })
        .finally(() => {
          if (this.cancelCredentialTimer === null) this.armCredentialTimer();
        });
    }, delay);
  }

  /**
   * Rewrite the login file when the token has less than the restart margin left
   * (`token-policy.ts`): before a turn, after one, and from the renewal timer mid-turn.
   * Serialized; a failure while the old token is still good is logged, not thrown — the turn
   * goes ahead on it — and one with the token already expired fails the turn.
   */
  refreshCredentials(): Promise<void> {
    const write = this.credentialWriter;
    if (write === null || this.closed || !this.host.tracker.stale(this.threadId)) return this.credentialWork;
    return this.queueCredentialWork(async () => {
      if (this.closed || !this.host.tracker.stale(this.threadId)) return;
      try {
        await this.writeGrant(write, await this.token());
      } catch (error) {
        const remaining = this.host.tracker.remainingMs(this.threadId);
        if (remaining !== null && remaining <= 0) throw error;
        this.host.logger.warn(`box ${this.box.boxId}: could not renew the login of ${this.threadId}; it keeps the current one`, error);
      }
    });
  }

  /** The account's login file on this machine; null when there is none. */
  hostLogin(): Promise<string | null> {
    return this.host.hostLoginText(this);
  }

  /** Write `content` into the box at `hostPath`'s mapped path (parents created); answers the box path. */
  async writeFile(hostPath: string, content: string | Uint8Array, mode = 0o600): Promise<string> {
    const target = this.toBox(hostPath);
    await this.connection.writeFile(target, content, { mode, mkdirs: true });
    return target;
  }

  /** Copy a host file (an attachment) into the box at the same (mapped) path; answers the box path. */
  async copyIn(hostPath: string): Promise<string> {
    const target = this.toBox(hostPath);
    await this.connection.writeFile(target, createReadStream(hostPath), { mode: 0o600, mkdirs: true });
    return target;
  }

  /**
   * The adapter context a box session resolves attachments through: each one a turn names is
   * copied into the box at its own (mapped) path before the turn, and named by that box path;
   * the attachments dir is the box's too.
   */
  adapterContext(context: AdapterContext): AdapterContext {
    return {
      ...context,
      resolveAttachmentPath: async (threadId, attachmentId) =>
        this.copyIn(await context.resolveAttachmentPath(threadId, attachmentId)),
      attachmentsDir: (threadId) => this.toBox(context.attachmentsDir(threadId))
    };
  }

  /** Create directories in the box (mapped), owned by its working user. */
  async ensureDirs(hostPaths: readonly string[]): Promise<void> {
    if (hostPaths.length === 0) return;
    await this.connection.request("agent.ensurePaths", { paths: hostPaths.map((path) => this.toBox(path)) });
  }

  /**
   * Plan the launch's MCP servers (`mcp-plan.ts`) and register every bridged one, so the box's
   * `orq-agent mcp-bridge <serverId>` reaches the real server here. The adapter writes the plan
   * into its CLI's config.
   */
  async bridgeMcpServers(
    servers: readonly McpServerSpec[],
    options: {
      /**
       * `launch` (default): the registrations end with this launch ({@link close}). `caller`: the
       * caller ends them with `release` — a shared server (OpenCode's) outlives the thread whose
       * launch started it.
       */
      owner?: "launch" | "caller";
    } = {}
  ): Promise<BoxMcpBridgeResult> {
    const runInBox = await this.host.runInBoxNames(this.input.agent, this.input.profile);
    const plan = planMcpBridges(servers, { runInBox, sys: this.sys });
    const owned = options.owner !== "caller";
    const ids = plan.bridged.map((server) => server.serverId);
    const release = owned
      ? () => Promise.resolve()
      : () => removeMcpBridgeEntries(this.host.appdir, this.box.boxId, ids).catch(() => undefined);
    try {
      for (const server of plan.bridged) await this.register(server.name, server.serverId, server.target, owned);
    } catch (error) {
      await release();
      throw error;
    }
    return { ...plan, release };
  }

  /**
   * Bridge one HTTP endpoint on this machine — Orquester's own session-tool endpoint — into the
   * box: its credential stays here, in the bridge's request headers, and the box's CLI runs
   * `orq-agent mcp-bridge <serverId>` as a stdio server. No box port, no Host-header exception.
   */
  async bridgeHttp(name: string, url: string, headers: Record<string, string>): Promise<{ command: string; args: string[] }> {
    const serverId = newMcpBridgeServerId();
    await this.register(name, serverId, { transport: "http", url, headers });
    return mcpBridgeArgv(this.sys, serverId);
  }

  private async register(
    name: string,
    serverId: string,
    target: Parameters<typeof writeMcpBridgeEntry>[1]["target"],
    owned = true
  ): Promise<void> {
    const ended = () => new BoxLaunchError("BOX_UNAVAILABLE", "This box launch has already ended.");
    if (this.closed && owned) throw ended();
    await writeMcpBridgeEntry(this.host.appdir, {
      version: MCP_BRIDGE_ENTRY_VERSION,
      boxId: this.box.boxId,
      serverId,
      name,
      threadId: this.threadId,
      target,
      createdAt: new Date(this.host.now()).toISOString()
    });
    if (!owned) return;
    if (this.closed) {
      // Closed during the write: close() did not know this entry.
      await removeMcpBridgeEntries(this.host.appdir, this.box.boxId, [serverId]);
      throw ended();
    }
    this.bridgeIds.push(serverId);
  }

  /** The Grok `auth_provider_command` for this launch's account (`orq-agent token grok`). */
  grokAuthCommand(): string {
    const agentPath = this.sys.agentPath;
    const quoted = this.sys.os === "win32" ? `"${agentPath.replace(/"/g, "")}"` : `'${agentPath.replace(/'/g, "'\\''")}'`;
    const account = this.accountId.replace(/[^A-Za-z0-9._-]/g, "");
    return `${quoted} token grok --account ${account}`;
  }

  /**
   * Sync the profile's prepared dir into the box again: a launch file was rendered in it on this
   * machine after {@link AgentHostBoxes.launch} synced it (Grok's `config.toml`, whose plugin list
   * needs `grok inspect` in the box first). A no-op for a Global thread.
   */
  async syncProfile(): Promise<void> {
    const preparedDir = this.input.profile?.preparedDir;
    if (preparedDir === undefined || preparedDir.length === 0) return;
    try {
      await this.host.sync.ensureSynced(
        this.box.boxId,
        { agent: this.input.agent, configRoots: [preparedDir], threadId: this.threadId },
        this.input.signal
      );
    } catch (error) {
      throw new BoxLaunchError(
        "BOX_SYNC_FAILED",
        `The agent's configuration could not be synced into the box, so it was not started: ${describeBoxFailure(error)}`
      );
    }
  }

  /** The session ended: its bridge registrations go, and so does its token tracking. Idempotent. */
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.cancelCredentialTimer?.();
    this.cancelCredentialTimer = null;
    this.host.tracker.forget(this.threadId);
    if (this.host.credentialLaunches.get(this.threadId) === this) this.host.credentialLaunches.delete(this.threadId);
    this.host.unwatchHostLogin(this);
    const ids = this.bridgeIds.splice(0);
    await removeMcpBridgeEntries(this.host.appdir, this.box.boxId, ids).catch((error: unknown) => {
      this.host.logger.warn(`box ${this.box.boxId}: could not remove the session's MCP bridge entries`, error);
    });
  }
}

/** What a box thread's turn end hands {@link AgentHostBoxes.turnEnded} (the orchestrator's hook). */
export interface BoxTurnEnd {
  threadId: string;
  adapter: AgentAdapterId;
  cwd: string;
  box: HostThreadBox;
  profile?: HostThreadProfile;
  launchEnv?: Record<string, string>;
  homePath?: string;
  resumeCursor: unknown;
}

/** What a box thread's live turn start hands {@link AgentHostBoxes.turnStarted}. */
export interface BoxTurnStart {
  threadId: string;
  box: HostThreadBox;
}

export interface AgentHostBoxes {
  /** Prepare one CLI start in a box. Rejects with a {@link BoxLaunchError} the chat shows. */
  launch(input: BoxLaunchInput): Promise<BoxLaunch>;
  /**
   * The orchestrator's `onTurnEnded` for a box thread: mirror the transcript, close the change
   * set, and renew a login file that runs short (Claude).
   */
  turnEnded(input: BoxTurnEnd): void;
  /**
   * The orchestrator's `onTurnStarted` for a box thread: mark the turn in the daemon's config
   * sync, so the box changes it makes become its change set.
   */
  turnStarted(input: BoxTurnStart): void;
  /** The checkpoint service's git runner for a box project's repository. */
  gitRunner(box: HostThreadBox): Promise<GitRunner>;
}

export interface AgentHostBoxesOptions {
  appdir: string;
  /** `connectBoxRelay` (production) or a test double; null: box threads fail with a clear message. */
  connector: BoxConnector | null;
  tokens: BoxTokenSource;
  sync: BoxSyncClient;
  logger: AdapterLogger;
  now?: () => number;
  /** Run `callback` after `delayMs` (unref'd); answers its cancel. Tests: a manual clock. */
  schedule?: (callback: () => void, delayMs: number) => () => void;
  /**
   * True while another host still serves threads of this appdir (a host update): its MCP bridge
   * entries are left alone. Otherwise every entry found at the start is a dead host's, and goes.
   */
  otherHostServes?: boolean;
  /** Install commands by agent instead of the registry's (tests: a stand-in CLI, no network). */
  installCommands?: Partial<Record<AgentAdapterId, string>>;
  /** Reads and watches the accounts' login files on this machine. Default: node:fs. */
  loginFiles?: Pick<CredentialFiles, "read" | "watch">;
}

/** The session ref a resume cursor names, per adapter (Claude `resume`, Codex `threadId`, Grok/OpenCode `sessionId`). */
export function boxSessionRefOf(adapter: AgentAdapterId, cursor: unknown): string | null {
  if (typeof cursor !== "object" || cursor === null) return null;
  const record = cursor as Record<string, unknown>;
  const value = adapter === "claude" ? record.resume : adapter === "codex" ? record.threadId : record.sessionId;
  return typeof value === "string" && value.length > 0 ? value : null;
}

/** The directory a box thread's CLI reads its config and writes its transcripts in (host path). */
export function boxConfigRootOf(input: {
  adapter: AgentAdapterId;
  homePath?: string;
  launchEnv?: Record<string, string>;
  profile?: HostThreadProfile;
}): string | null {
  // A Codex profile chat runs with CODEX_HOME = its prepared home (`adapters/codex/profile.ts`).
  if (input.adapter === "codex" && input.profile !== undefined) return input.profile.preparedDir;
  return input.launchEnv?.[ACCOUNT_HOME_ENV_VAR[input.adapter]] ?? input.homePath ?? null;
}

function versionKey(connection: BoxConnection, bin: string): string {
  return `${connection.boxId}\u0000${bin}`;
}

/** A box's git runner, on `connection` with the login PATH `path`. */
interface BoxGit {
  connection: BoxConnection;
  path: string;
  runner: GitRunner;
}

class AgentHostBoxesImpl implements AgentHostBoxes {
  readonly appdir: string;
  readonly tokens: BoxTokenSource;
  readonly sync: BoxSyncClient;
  readonly logger: AdapterLogger;
  readonly tracker: BoxTokenTracker;
  readonly now: () => number;
  readonly schedule: (callback: () => void, delayMs: number) => () => void;
  private readonly pool: BoxConnectionPool;
  /** The entries of hosts that died without closing their launches are gone; no launch starts before. */
  private readonly staleBridgesCleared: Promise<void>;
  private readonly installCommands: Partial<Record<AgentAdapterId, string>> | undefined;
  /** One install (or lookup) of a CLI per box at a time. */
  private readonly cliLookups = new Map<string, Promise<{ bin: string; path: string }>>();
  private readonly versions = new Map<string, Promise<string | null>>();
  private readonly gitRunners = new Map<string, Promise<BoxGit>>();
  /** The live launch of each thread whose CLI reads its login from a file in the box (Claude). */
  readonly credentialLaunches = new Map<string, BoxLaunch>();
  private readonly loginFiles: Pick<CredentialFiles, "read" | "watch">;
  /** Per login file on this machine, its watch and the launches whose box holds a copy of it. */
  private readonly loginWatches = new Map<string, { launches: Set<BoxLaunch>; stop: () => void }>();
  /** Per thread, the tail of its turn-start and turn-end daemon calls (see {@link inTurnOrder}). */
  private readonly turnCalls = new Map<string, Promise<void>>();
  private procSeq = 0;

  constructor(options: AgentHostBoxesOptions) {
    this.appdir = options.appdir;
    this.tokens = options.tokens;
    this.sync = options.sync;
    this.logger = options.logger;
    this.now = options.now ?? Date.now;
    this.schedule =
      options.schedule ??
      ((callback, delayMs) => {
        const timer = setTimeout(callback, delayMs);
        timer.unref?.();
        return () => clearTimeout(timer);
      });
    this.tracker = new BoxTokenTracker(this.now);
    this.pool = new BoxConnectionPool(options.connector);
    this.staleBridgesCleared =
      options.otherHostServes === true
        ? Promise.resolve()
        : clearMcpBridgeEntries(options.appdir).catch((error: unknown) => {
            this.logger.warn("boxes: could not remove the MCP bridge entries an earlier host left", error);
          });
    this.installCommands = options.installCommands;
    this.loginFiles = options.loginFiles ?? nodeCredentialFiles(agentAccountsDir(options.appdir));
  }

  /** The login file on this machine a launch's box login is a copy of, or null for an agent without one. */
  private hostLoginPath(launch: BoxLaunch): string | null {
    const agent = launch.input.agent;
    return isTokenAgent(agent) && launch.input.home.path.length > 0 ? credentialPath(launch.input.home.path, agent) : null;
  }

  /**
   * Watch the launch's account login on this machine: every rewrite has the launch look whether
   * the token changed ({@link BoxLaunch.adoptHostLogin}). One watch per file, shared by its launches.
   */
  watchHostLogin(launch: BoxLaunch): void {
    const path = this.hostLoginPath(launch);
    if (path === null) return;
    let entry = this.loginWatches.get(path);
    if (entry === undefined) {
      const launches = new Set<BoxLaunch>();
      const stop = this.loginFiles.watch(path, () => {
        for (const watcher of launches) {
          void watcher.adoptHostLogin().catch((error: unknown) => {
            this.logger.warn(`box ${watcher.box.boxId}: could not hand ${watcher.threadId} the account's renewed login`, error);
          });
        }
      });
      entry = { launches, stop };
      this.loginWatches.set(path, entry);
    }
    entry.launches.add(launch);
  }

  unwatchHostLogin(launch: BoxLaunch): void {
    const path = this.hostLoginPath(launch);
    const entry = path === null ? undefined : this.loginWatches.get(path);
    if (path === null || entry === undefined || !entry.launches.delete(launch) || entry.launches.size > 0) return;
    entry.stop();
    this.loginWatches.delete(path);
  }

  /** The access token of the launch's account login on this machine; null when the file has none (or is mid-rewrite). */
  async hostLoginToken(launch: BoxLaunch): Promise<string | null> {
    const agent = launch.input.agent;
    const text = await this.hostLoginText(launch);
    return text === null || !isTokenAgent(agent) ? null : (grantFromCredentials(agent, text)?.accessToken ?? null);
  }

  /** The launch's account login file on this machine; null when there is none. */
  async hostLoginText(launch: BoxLaunch): Promise<string | null> {
    const path = this.hostLoginPath(launch);
    return path === null ? null : this.loginFiles.read(path);
  }

  /** A detached process id: unique per launch, readable in the box's process list. */
  newProcId(input: Pick<BoxLaunchInput, "threadId" | "agent">): string {
    this.procSeq += 1;
    return `${this.procIdPrefix(input)}${this.now().toString(36)}-${this.procSeq.toString(36)}`;
  }

  cachedVersion(connection: BoxConnection, bin: string, probe: () => Promise<string | null>): Promise<string | null> {
    const key = versionKey(connection, bin);
    let entry = this.versions.get(key);
    if (entry === undefined) {
      entry = probe();
      this.versions.set(key, entry);
      // An unreadable version is asked again next time (the box may have been reinstalling).
      void entry.then((value) => {
        if (value === null) this.versions.delete(key);
      });
    }
    return entry;
  }

  forgetVersion(connection: BoxConnection, bin: string): void {
    this.versions.delete(versionKey(connection, bin));
  }

  async launch(input: BoxLaunchInput): Promise<BoxLaunch> {
    const accountId = input.home.kind === "account" ? (input.home.accountId ?? "") : "";
    // The System account (the daemon user's own CLI logins) never runs in a box — its
    // tokens are refreshed outside Orquester, so the broker cannot hand one out safely.
    if (isTokenAgent(input.agent) && accountId.length === 0) {
      throw new BoxLaunchError(
        "BOX_SYSTEM_ACCOUNT",
        "Chats in a box project run with an Orquester-managed account. Pick an account for this chat (Settings → Accounts adds one), then send the message again."
      );
    }
    await this.staleBridgesCleared;
    try {
      return await this.launchOnce(input, accountId);
    } catch (error) {
      // The box's link dropped mid-launch: orq-agent restarted, as when the update it deferred
      // while the chat's CLI ran applies the moment a launch stops that CLI (an account switch).
      // The pool waits for the link to come back; the launch runs again from the start, once.
      if (!(error instanceof BoxLaunchError) || !isLinkDrop(error.cause) || input.signal?.aborted === true) throw error;
      this.logger.warn(`box ${input.box.boxId}: the link dropped while ${input.threadId} launched; launching again once it is back`);
      return this.launchOnce(input, accountId);
    }
  }

  private async launchOnce(input: BoxLaunchInput, accountId: string): Promise<BoxLaunch> {
    const connection = await this.pool.get(input.box, input.signal !== undefined ? { signal: input.signal } : {});
    // The live connection's facts win: a re-provisioned agent may report a new path.
    const box: HostThreadBox = { ...input.box, sys: connection.sys, paths: connection.paths };

    // A leftover CLI of this thread is stopped BEFORE anything is synced: one still running would
    // keep appending to the very transcript a resume pushes (and the push compares against).
    if (input.sync !== false && input.agent !== "opencode") await this.sweepThreadProcs(connection, input);
    if (input.sync !== false) {
      const configRoots = [input.configRoot ?? input.home.path, ...(input.extraConfigRoots ?? []), ...(input.profile !== undefined ? [input.profile.preparedDir] : [])].filter(
        (root, index, all): root is string => typeof root === "string" && root.length > 0 && all.indexOf(root) === index
      );
      try {
        input.onProgress?.("Syncing the agent configuration into the box…");
        await this.sync.ensureSynced(box.boxId, { agent: input.agent, configRoots, threadId: input.threadId }, input.signal);
        // Also for a new session: this is what makes the box's history dir the shared one.
        await this.sync.pushForResume(
          box.boxId,
          { agent: input.agent, configRoot: input.configRoot ?? input.home.path, cwd: input.cwd, sessionRef: input.resumeSessionRef ?? null },
          input.signal
        );
      } catch (error) {
        throw new BoxLaunchError(
          "BOX_SYNC_FAILED",
          `The agent's configuration could not be synced into the box, so it was not started: ${describeBoxFailure(error)}`,
          { cause: error }
        );
      }
    }

    const cli = await this.resolveCli(connection, input);
    return new BoxLaunch(this, input, connection, box, cli.bin, cli.path, accountId);
  }

  /**
   * A thread starts its CLI only once its previous session is gone (one live session per
   * thread), so a detached process of the thread still running in the box is a leftover: a host
   * that died without its teardown never stopped it, and nothing would ever reattach to it. It
   * is stopped here, before the new one starts and before its transcript is synced (never
   * OpenCode's, whose server a project's threads share). A box that cannot list its processes, or
   * a leftover that does not end, fails the start: the new CLI would run beside the old one.
   */
  private async sweepThreadProcs(connection: BoxConnection, input: BoxLaunchInput): Promise<void> {
    const prefix = this.procIdPrefix(input);
    let procs: BoxDetachedProcInfo[];
    try {
      procs = await connection.request("proc.list", {});
    } catch (error) {
      throw new BoxLaunchError(
        "BOX_UNAVAILABLE",
        `The box could not list its processes, so this chat could not make sure an earlier run of its agent has stopped: ${describeBoxFailure(error)}`,
        { cause: error }
      );
    }
    for (const proc of procs) {
      if (!proc.procId.startsWith(prefix)) continue;
      if (proc.running) {
        this.logger.warn(`box ${connection.boxId}: stopping a ${input.agent} process an earlier host left running for ${input.threadId}`);
        await this.stopLeftover(connection, proc);
      }
      // The box refuses to release a process that still runs (BUSY): only an ended one is released.
      await connection.request("proc.release", { procId: proc.procId }).catch((error: unknown) => {
        this.logger.warn(`box ${connection.boxId}: could not release the ended process ${proc.procId}`, error);
      });
    }
  }

  /**
   * SIGKILL a leftover and wait for the box to report its exit — on an attach from its current
   * output end, the one exit signal the protocol has — within {@link LEFTOVER_STOP_DEADLINE_MS}.
   * An attach that ends without the exit (the link dropped) is settled by listing again.
   */
  private async stopLeftover(connection: BoxConnection, proc: BoxDetachedProcInfo): Promise<void> {
    const handle = connection.attach(proc.procId, proc.outputBytes);
    // Nobody reads the leftover's output: drained, so it never holds the exit back.
    handle.stdout.resume();
    handle.stderr.resume();
    const exited = new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => resolve(false), LEFTOVER_STOP_DEADLINE_MS);
      timer.unref?.();
      const done = (value: boolean): void => {
        clearTimeout(timer);
        resolve(value);
      };
      handle.once("exit", () => done(true));
      handle.on("detached", () => done(false));
      handle.once("error", () => done(false));
    });
    await connection.request("proc.signal", { procId: proc.procId, signal: "SIGKILL" }).catch(() => {
      handle.kill("SIGKILL");
    });
    if (await exited) return;
    const listed = await connection.request("proc.list", {}).catch(() => null);
    const still = listed === null ? undefined : listed.find((entry) => entry.procId === proc.procId);
    if (listed !== null && (still === undefined || !still.running)) return;
    throw new BoxLaunchError(
      "BOX_UNAVAILABLE",
      "An earlier run of this chat's agent is still running in the box and could not be stopped. Try again in a moment, or restart the box."
    );
  }

  /** Every detached process id of a thread's agent starts with this. */
  private procIdPrefix(input: Pick<BoxLaunchInput, "threadId" | "agent">): string {
    const thread = input.threadId.replace(/[^A-Za-z0-9-]/g, "").slice(0, 36);
    return `agent-${input.agent}-${thread}-`;
  }

  private resolveCli(connection: BoxConnection, input: BoxLaunchInput): Promise<{ bin: string; path: string }> {
    const key = `${connection.boxId}\u0000${input.agent}`;
    let entry = this.cliLookups.get(key);
    if (entry === undefined) {
      entry = (async () => {
        const path = await boxLoginPath(connection);
        const installCommand = this.installCommands?.[input.agent];
        const found = await ensureBoxAgentCli(connection, input.agent, {
          path,
          ...(input.onProgress !== undefined ? { onProgress: input.onProgress } : {}),
          ...(input.box.systemPackages === true ? { systemPackages: true } : {}),
          ...(installCommand !== undefined ? { installCommand } : {})
        });
        if (found.installed) this.versions.clear();
        return { bin: found.bin, path: found.path };
      })();
      this.cliLookups.set(key, entry);
      // A failed lookup (an install that did not work) is tried again on the next start; a found
      // CLI is re-checked then too, so an uninstall in the box is noticed.
      void entry.then(
        () => this.cliLookups.delete(key),
        () => this.cliLookups.delete(key)
      );
    }
    return entry;
  }

  turnEnded(input: BoxTurnEnd): void {
    const agent = input.adapter;
    if (agent === "antigravity") return;
    // A login file that runs short is renewed while the CLI is between turns.
    void this.credentialLaunches
      .get(input.threadId)
      ?.refreshCredentials()
      .catch((error: unknown) => {
        this.logger.warn(`box ${input.box.boxId}: the login of ${input.threadId} could not be renewed after its turn`, error);
      });
    const configRoot = boxConfigRootOf({
      adapter: input.adapter,
      ...(input.homePath !== undefined ? { homePath: input.homePath } : {}),
      ...(input.launchEnv !== undefined ? { launchEnv: input.launchEnv } : {}),
      ...(input.profile !== undefined ? { profile: input.profile } : {})
    });
    const boxId = input.box.boxId;
    this.inTurnOrder(input.threadId, async () => {
      if (configRoot !== null) {
        await this.sync
          .pullAfterTurn(boxId, {
            agent,
            configRoot,
            cwd: input.cwd,
            sessionRef: boxSessionRefOf(input.adapter, input.resumeCursor)
          })
          .catch((error: unknown) => {
            this.logger.warn(`box ${boxId}: the transcript of ${input.threadId} could not be mirrored back after its turn`, error);
          });
      }
      await this.sync.turnEnded(boxId, input.threadId).catch((error: unknown) => {
        this.logger.warn(`box ${boxId}: the turn's configuration changes of ${input.threadId} could not be collected`, error);
      });
    });
  }

  turnStarted(input: BoxTurnStart): void {
    const boxId = input.box.boxId;
    this.inTurnOrder(input.threadId, () =>
      this.sync.turnStarted(boxId, input.threadId).catch((error: unknown) => {
        // Not fatal: the turn's box changes are then grouped by the daemon's idle debounce.
        this.logger.warn(`box ${boxId}: the start of a turn of ${input.threadId} could not be noted for its configuration changes`, error);
      })
    );
  }

  /**
   * Run a thread's turn-start or turn-end daemon calls one after another, in the order the turns
   * started and ended: a start mark sent while the previous turn's end is still in flight would
   * otherwise be cleared by it, and a short turn's end could overtake its own start. Never blocks
   * the turn (callers do not wait); every call has its own deadline, so the chain always moves on.
   */
  private inTurnOrder(threadId: string, run: () => Promise<void>): void {
    const next = (this.turnCalls.get(threadId) ?? Promise.resolve()).then(run).catch((error: unknown) => {
      this.logger.warn(`agent-host: a box turn call of ${threadId} failed`, error);
    });
    this.turnCalls.set(threadId, next);
    void next.then(() => {
      if (this.turnCalls.get(threadId) === next) this.turnCalls.delete(threadId);
    });
  }

  gitRunner(box: HostThreadBox): Promise<GitRunner> {
    let entry = this.gitRunners.get(box.boxId);
    if (entry === undefined) {
      entry = (async () => {
        const connection = await this.pool.get(box);
        const path = await boxLoginPath(connection);
        return { connection, path, runner: createBoxGitRunner({ connection, path }) };
      })();
      this.gitRunners.set(box.boxId, entry);
      entry.catch(() => {
        if (this.gitRunners.get(box.boxId) === entry) this.gitRunners.delete(box.boxId);
      });
    } else {
      this.renewGitRunner(box.boxId, entry);
    }
    return entry.then(({ runner }) => runner);
  }

  /**
   * Replace a box's git runner once its login PATH is another: a runner made while the PATH probe
   * failed has only the fallback one. The probe may take its whole deadline again, so no git
   * command waits for it.
   */
  private renewGitRunner(boxId: string, entry: Promise<BoxGit>): void {
    void entry
      .then(async ({ connection, path: held }) => {
        const path = await boxLoginPath(connection);
        if (path === held || this.gitRunners.get(boxId) !== entry) return;
        this.gitRunners.set(boxId, Promise.resolve({ connection, path, runner: createBoxGitRunner({ connection, path }) }));
      })
      .catch(() => undefined);
  }

  /** The "Run in box" switches for `agent`: Agent config's (`box-mcp.json`) plus the profile's own items. */
  async runInBoxNames(agent: AgentAdapterId, profile: HostThreadProfile | undefined): Promise<Set<string>> {
    const names = new Set<string>();
    try {
      for (const name of runInBoxServerNames(JSON.parse(await readFile(boxMcpSettingsPath(this.appdir), "utf8")) as unknown, agent)) {
        names.add(name);
      }
    } catch {
      // No switches set: every server runs on the host.
    }
    if (profile !== undefined) {
      try {
        const manifest = JSON.parse(await readFile(join(sessionProfileDir(this.appdir, profile.profileId), "profile.json"), "utf8")) as unknown;
        const items = (manifest as { items?: unknown }).items;
        for (const item of Array.isArray(items) ? items : []) {
          const record = item as { kind?: unknown; name?: unknown; enabled?: unknown; mcp?: { runInBox?: unknown } };
          if (record?.kind === "mcp" && typeof record.name === "string" && record.enabled !== false && record.mcp?.runInBox === true) {
            names.add(record.name);
          }
        }
      } catch {
        // An unreadable profile source runs its servers on the host — the safe default.
      }
    }
    return names;
  }
}

export function createAgentHostBoxes(options: AgentHostBoxesOptions): AgentHostBoxes {
  return new AgentHostBoxesImpl(options);
}

/** The context's box support, or the error a box thread's start fails with without it. */
export function requireBoxes(context: { boxes?: AgentHostBoxes }): AgentHostBoxes {
  if (context.boxes === undefined) {
    throw new BoxLaunchError(
      "BOX_UNAVAILABLE",
      "This chat's project runs in a box, and this agent host cannot start agents in boxes. It picks that up when it restarts after the next Orquester update."
    );
  }
  return context.boxes;
}
