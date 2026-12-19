import type { FastifyInstance } from "fastify";
import { tmpdir } from "node:os";
import type { Readable } from "node:stream";
import { agentChatThreadAttachmentsDir, appTmpDir } from "@orquester/config";
import { desktopRoutes, type SecretRunSummary, type BoxSummary, type DesktopActionRequest, type DesktopActionResponse, type DeviceActionInput, type DeviceLeaseSummary, type DevicePlatform, type EventMessage, type WakeMachineResponse } from "@orquester/api";
import { PRINCIPAL_TOKEN_HEADER, type CallerPrincipal, type HtmlRenderAppearance, type HtmlRenderReference } from "@orquester/api/agent-chat";
import type { Broadcaster } from "../broadcaster.ts";
import type { AgentChatService } from "../agent-chat/service.ts";
import { HtmlRenderPublishError } from "../agent-chat/html-render-publish.ts";
import { HtmlPreviewError, type HtmlPreview } from "../html-preview/index.ts";
import { isUploadTooLarge, UploadTooLargeError } from "../upload-stream.ts";
import { FsTools, type ListFilesResult, type ReadFileWindowResult } from "./fs-tools.ts";
import type { BoxRegistry } from "../boxes/contracts.ts";
import { boxUsesAccount, GONE_STATES, type TokenBrokerSession } from "../boxes/broker/broker.ts";
import { mintPrincipalToken } from "./principal.ts";
// boxes: the temporary-box operations (Ephemeral AI VMs spec §13), types only.
import type { BoxExecRequest, BoxExecResult, BoxForwardResult, BoxJobOutput, BoxTransferResult } from "../boxes/temporary/contract.ts";
import type { TemporaryBoxTools } from "../boxes/temporary/tools.ts";
// Devices: the device tools' operations (devices spec §9), types and the outcome adapter.
import {
  runDeviceTool,
  type DeviceCallOptions,
  type DeviceOpenPlan,
  type DeviceToolActionResult,
  type DeviceToolCloseInput,
  type DeviceToolForwardInput,
  type DeviceToolForwardResult,
  type DeviceToolInstallInput,
  type DeviceToolInstallResult,
  type DeviceToolList,
  type DeviceToolOpenInput,
  type DeviceToolOpenResult,
  type DeviceToolsPort
} from "../devices/tools-port.ts";
// Desktops: desktop_action's operation (desktop agents spec 2026-11-10 §2.5) and its refusals.
import { DesktopError } from "../desktops/errors.ts";
// GPT Image: generate_image's operation (GPT Image design 2026-11-10 §6), types and the outcome adapter.
import { runGptImageTool, type GptImageCallOptions, type GptImageToolInput, type GptImageToolPort, type GptImageToolResult } from "../gpt-image/tool-port.ts";

export type { DeviceCallOptions };
export type { GptImageCallOptions };

export type DaemonMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
export interface DaemonResponse { status: number; body: unknown }

/**
 * One request's options. `principal` (unified MCP design 2026-10-15, `@orquester/api`
 * `agent-chat/principal.ts`): who the request acts for — the in-process client mints a single-use
 * nonce for it (`./principal.ts`), sends it in the principal header, and releases it once the
 * request settled; the route reads `request.principal`. Absent: the request is the user's.
 */
export interface DaemonRequestOptions { query?: Record<string, string>; body?: unknown; principal?: CallerPrincipal }

/** An answer or a refusal whose message is written for the agent; never a throw. */
export type DaemonOutcome<T> = { ok: true; value: T } | { ok: false; code: string; message: string };

/** `html_render` (design 2026-10-14 §2.1): a page for the calling thread. */
export interface HtmlRenderPublishRequest {
  threadId: string;
  html: string;
  title: string;
  height: number;
  signal?: AbortSignal;
}

/** `html_preview` (design 2026-10-14 §2.1). */
export interface HtmlPreviewRequest {
  threadId: string;
  html: string;
  width?: number;
  appearance?: HtmlRenderAppearance;
  signal?: AbortSignal;
}

export type { HtmlPreview };

// boxes: begin
/**
 * One temporary-box operation's options: who acts (`withPrincipal` forces the caller's, as for
 * `request`) and the call's abort. The daemon enforces ownership with that principal: an agent
 * reaches only its own chat's boxes.
 */
export interface DaemonBoxCallOptions {
  principal?: CallerPrincipal;
  signal?: AbortSignal;
}

/** `desktop_action`'s options: who acts (forced by `withPrincipal`, as for `request`) and the call's abort. */
export interface DaemonDesktopCallOptions {
  principal?: CallerPrincipal;
  signal?: AbortSignal;
}

/** `machineWakeApproved`'s options: who acts (forced by `withPrincipal`, as for `request`). */
export interface DaemonMachineCallOptions {
  principal?: CallerPrincipal;
}

/** What `machineWakeApproved` runs on (the machines registry, `machines/routes.ts` `wakeApprovedForAgent`). */
export interface MachineWakeToolPort {
  wakeApproved(machineId: string, threadId: string): Promise<DaemonOutcome<WakeMachineResponse>>;
}

/**
 * What `run_with_secrets` and `get_secret_run` run on (the Secrets management plugin, `secrets/wiring.ts`).
 * Every call is for one agent chat: `threadId` and its canonical `projectPath` come from the bound
 * principal, never from arguments. `approved`: the owner approved exactly this run on its card.
 */
export interface SecretRunsToolPort {
  start(input: { threadId: string; projectPath: string; body: unknown; approved?: { remember: boolean } }): Promise<DaemonOutcome<SecretRunSummary>>;
  read(runId: string, threadId: string, waitMs: number, signal?: AbortSignal): Promise<DaemonOutcome<SecretRunSummary>>;
  cancel(runId: string, threadId: string): Promise<DaemonOutcome<SecretRunSummary>>;
}

/** The secret-run operations' options: who acts (forced by `withPrincipal`) and the call's signal. */
export interface DaemonSecretRunOptions {
  principal?: CallerPrincipal;
  signal?: AbortSignal;
}

/** What `desktopAction` runs an action on (the desktop manager). */
export interface DesktopActionPort {
  runAction(desktopId: string, request: unknown, signal?: AbortSignal): Promise<DesktopActionResponse>;
}

/** A box a chat's account reaches, and whether it has an account already (`boxUsesAccount`, what `token.get` answers by). */
export interface DaemonChatBox {
  boxId: string;
  /** What a card calls it: the project's name, or provider and size. */
  label: string;
  usesAccount(accountId: string): boolean;
}
// boxes: end

/**
 * The one seam between the MCP tools and the daemon (spec §4.2). Production
 * runs the daemon's own routes in-process with the caller's bearer, so every
 * gate, validation and error code is the GUI's by construction.
 */
/** Where `show_image` / `generate_image` may read a host image from besides the sandbox (`DaemonApi.chatImageRoots`). */
export interface ChatImageRoots {
  attachmentsDir: string;
  tempDirs: string[];
  /** The appdir: every chat's attachments and the pending uploads under it are another chat's, wherever a root reaches. */
  appDir?: string;
}

export interface DaemonApi {
  request(method: DaemonMethod, path: string, opts?: DaemonRequestOptions): Promise<DaemonResponse>;
  /** Owns `bytes`: reads it or destroys it. InjectDaemonApi never throws here — a failed upload is an answer (§4.5 codes), as over HTTP. */
  uploadAttachment(sessionId: string, meta: { name: string; type?: string }, bytes: Readable): Promise<{ status: number; value: unknown }>;
  subscribe(listener: (event: EventMessage) => void): () => void;
  /** Publish a visual page into `threadId` (its project's images inlined, heights measured). */
  publishHtmlRender(request: HtmlRenderPublishRequest): Promise<DaemonOutcome<HtmlRenderReference>>;
  /** Screenshot a page in headless Chromium, as `threadId`'s reader would see it. */
  previewHtmlRender(request: HtmlPreviewRequest): Promise<DaemonOutcome<HtmlPreview>>;
  /**
   * A directory listing inside the sandbox (`FsTools.listFiles`, D-19): a relative path is taken from `fsRoot`. Throws
   * `ToolError`s written for the agent. Optional so the many test doubles of this seam need not grow it; `read_file`
   * answers UNAVAILABLE without it.
   */
  listDirectory?(path: string): Promise<ListFilesResult>;
  /** A text file's byte window inside the sandbox (`FsTools.readFileWindow`); a directory throws `FsDirectoryError`. */
  readFileRange?(path: string, opts: { offset?: number; maxBytes?: number }): Promise<ReadFileWindowResult>;
  // Images in chats (design 2026-11-10 §9.3): what `show_image` may read besides the sandbox. The thread is always the
  // CALLER's (`ToolCaller.threadId`), never an argument. Optional so the many test doubles of this seam need not grow
  // them; without them only sandbox paths resolve.
  /**
   * `threadId`'s own attachments directory, the host's temp directories (the daemon's, and the one its agents get) and
   * the appdir, whose agent threads' and pending uploads' directories are refused unless inside the thread's own.
   */
  chatImageRoots?(threadId: string): ChatImageRoots;
  /** One stored attachment of `threadId`, as its host path; null when that thread has none by that id. */
  chatAttachmentPath?(threadId: string, attachmentId: string): Promise<string | null>;
  // boxes: begin
  // The temporary-box operations (Ephemeral AI VMs spec §13): streamed or abortable, so not routes
  // (the box records are: `temporaryBoxRoutes`). Optional so the many test doubles of this seam
  // need not grow them; the box tools answer BOXES_DISABLED without them.
  /** Until the box is ready (event-driven), it fails, `timeoutMs` passes or the call aborts. */
  boxWaitReady?(boxId: string, timeoutMs: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxSummary>>;
  /** Run a command in the box: foreground (output tails) or a background job. */
  boxExec?(boxId: string, request: BoxExecRequest, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxExecResult>>;
  /** A background job's state and output tail; `waitMs` > 0 waits for its exit (bounded). */
  boxJobOutput?(boxId: string, jobId: string, waitMs: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxJobOutput>>;
  /** A file or directory from the calling chat's project into the box, streamed. */
  boxUpload?(boxId: string, request: { localPath: string; remotePath: string }, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxTransferResult>>;
  /** A file or directory from the box into the calling chat's project, streamed. */
  boxDownload?(boxId: string, request: { remotePath: string; localPath: string }, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxTransferResult>>;
  /** One regular file of the calling box chat's OWN project box, as the agent there names it, read whole up to `maxBytes`. */
  boxReadChatFile?(remotePath: string, maxBytes: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<{ bytes: Buffer }>>;
  /** A box port on a host loopback port, until the box is destroyed. */
  boxForwardPort?(boxId: string, port: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxForwardResult>>;
  /** The boxes a chat's account reaches: its project's box, and any temporary box that chat owns (`threadId`). None on the host. */
  boxesOfChat?(target: { projectPath: string; threadId?: string }): DaemonChatBox[];
  // boxes: end
  // Devices (devices spec §9): the calling chat's devices, for an agent principal only (the chat is
  // the principal's, never an argument). Optional like the box operations; the device tools answer
  // DEVICES_DISABLED without them, and they answer it themselves while the plugin is off.
  /** `list_devices`: hosts, profiles, this chat's leases, other chats' devices as busy. */
  devicesList?(opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolList>>;
  /** What `open_device` would rent first (its spend card), or nothing. */
  devicesPlanOpen?(platform: DevicePlatform, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceOpenPlan>>;
  /** Lease and boot a device (waits up to 9 min, then answers `starting`). */
  deviceOpen?(input: DeviceToolOpenInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolOpenResult>>;
  /** One `device_action` on one of the chat's devices (`device`: key or lease id; absent: its only one). */
  deviceAction?(device: string | undefined, input: DeviceActionInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolActionResult>>;
  /** Stream a build from the chat's project to the device's host and install it. */
  deviceInstall?(input: DeviceToolInstallInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolInstallResult>>;
  /** Release one of the chat's devices. */
  deviceClose?(input: DeviceToolCloseInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<{ lease: DeviceLeaseSummary }>>;
  /** List, add or remove a port forward from one of the chat's devices to its project. */
  deviceForward?(input: DeviceToolForwardInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolForwardResult>>;

  // Desktops (desktop agents spec 2026-11-10 §2.5): one desktop_action, answered as its route
  // (`desktopRoutes.actions`) answers, but abortable: the call going away ends a wait and stops a
  // long type or drag. Optional so the many test doubles of this seam need not grow it; the tool
  // posts to the route (not abortable) without it.
  desktopAction?(desktopId: string, request: DesktopActionRequest, opts?: DaemonDesktopCallOptions): Promise<DaemonResponse>;

  // GPT Image (GPT Image design 2026-11-10 §6): one generation for an agent principal's chat.
  // Optional like the device operations; generate_image answers GPT_IMAGE_DISABLED without it.
  /** Generate or edit one image with the plugin's ChatGPT account; writes the project copy when asked. */
  generateImage?(input: GptImageToolInput, opts?: GptImageCallOptions): Promise<DaemonOutcome<GptImageToolResult>>;

  // Machines (tailnet machines spec §4.8): `wake_machine`'s wake of an Ask-first machine after the
  // owner approved its card. In-process only (the machines route refuses an agent's wake of an
  // Ask-first machine), for an agent principal's chat. Optional like the device operations;
  // wake_machine answers MACHINES_UNAVAILABLE without it.
  machineWakeApproved?(machineId: string, opts?: DaemonMachineCallOptions): Promise<DaemonOutcome<WakeMachineResponse>>;
  // Secrets: runs of commands with secrets, for an agent principal's own chat only. No route reaches
  // them; `approved` is set only by run_with_secrets after the owner's card. Optional like the
  // device operations: the tools answer SECRETS_UNAVAILABLE without them.
  secretRunStart?(request: { body: unknown; approved?: { remember: boolean } }, opts?: DaemonSecretRunOptions): Promise<DaemonOutcome<SecretRunSummary>>;
  secretRunRead?(runId: string, waitMs: number, opts?: DaemonSecretRunOptions): Promise<DaemonOutcome<SecretRunSummary>>;
  secretRunCancel?(runId: string, opts?: DaemonSecretRunOptions): Promise<DaemonOutcome<SecretRunSummary>>;
  readonly fsRoot: string;
  readonly workspacesDir: string;
}

type ChatUploads = Pick<AgentChatService, "uploadAttachment" | "publishHtmlRender" | "previewHtmlRender"> &
  Partial<Pick<AgentChatService, "attachmentPath">>;

const HOST_RESTARTING: DaemonOutcome<never> = { ok: false, code: "HOST_UNAVAILABLE", message: "The agent host is restarting." };

/**
 * A visual page's refusal, as the agent reads it. The publisher's and the
 * preview's own messages are written for the agent and pass through; a failed
 * store's cause (the host's own text) is logged, never echoed.
 */
function visualRefusal(error: unknown): DaemonOutcome<never> {
  if (error instanceof HtmlRenderPublishError) {
    if (error.code === "cancelled") return { ok: false, code: "CANCELLED", message: error.message };
    if (error.code === "store-failed") {
      console.error("[session-tools] an html_render page could not be stored", error);
      return { ok: false, code: "UNAVAILABLE", message: "The page could not be saved. Try again in a few seconds." };
    }
    return { ok: false, code: "INVALID_ARGUMENT", message: error.message };
  }
  if (error instanceof HtmlPreviewError) {
    const code = error.code === "timeout" ? "TIMEOUT" : error.code === "cancelled" ? "CANCELLED" : "UNAVAILABLE";
    return { ok: false, code, message: error.message };
  }
  console.error("[session-tools] an html page failed", error);
  return { ok: false, code: "INTERNAL", message: "The page could not be rendered." };
}

/** A path the client reads: fixed, or read at every use (a long-lived client follows `PUT /api/config/daemon`). */
export type LivePath = string | (() => string);

// boxes: the answer while no box backend is wired (the external transport's clients, tests).
const BOXES_UNWIRED: DaemonOutcome<never> = { ok: false, code: "BOXES_DISABLED", message: "Temporary boxes are not available here." };

export class InjectDaemonApi implements DaemonApi {
  constructor(
    private readonly opts: {
      app: FastifyInstance;
      authorization: string | undefined;
      agentChat: ChatUploads | null;
      broadcaster: Broadcaster;
      fsRoot: LivePath;
      workspacesDir: LivePath;
      /** The appdir (`show_image`'s attachments and temp directories); absent: only sandbox paths resolve. */
      baseDir?: string;
      // boxes: the temporary-box backend (the daemon's own client of itself has it).
      boxes?: TemporaryBoxTools | null;
      // boxes: which paths live in a box project, for the file reads (absent: all host).
      boxRegistry?: () => BoxRegistry | undefined;
      // boxes: every session, as the token broker reads them (`boxesOfChat`).
      boxSessions?: () => Iterable<TokenBrokerSession>;
      // Devices: the device service (null while the plugin is off; absent: not wired here).
      devices?: () => DeviceToolsPort | null;
      // GPT Image: the image service (null while the plugin is off; absent: not wired here).
      gptImage?: () => GptImageToolPort | null;
      // Desktops: the desktop manager behind desktop_action (absent: the action route, not abortable).
      desktops?: () => DesktopActionPort;
      // Machines: the approved wake behind wake_machine's card (absent: not wired here).
      machines?: () => MachineWakeToolPort | null;
      // Secrets: the run engine behind run_with_secrets (null while the plugin is off; absent: not wired here).
      secretRuns?: () => SecretRunsToolPort | null;
    }
  ) {}

  get fsRoot(): string {
    return typeof this.opts.fsRoot === "function" ? this.opts.fsRoot() : this.opts.fsRoot;
  }

  get workspacesDir(): string {
    return typeof this.opts.workspacesDir === "function" ? this.opts.workspacesDir() : this.opts.workspacesDir;
  }

  async request(method: DaemonMethod, path: string, opts?: DaemonRequestOptions): Promise<DaemonResponse> {
    const qs = opts?.query ? new URLSearchParams(opts.query).toString() : "";
    const headers: Record<string, string> = { accept: "application/json" };
    if (this.opts.authorization) headers.authorization = this.opts.authorization;
    if (opts?.body !== undefined) headers["content-type"] = "application/json";
    // A fresh single-use nonce per request; `app.inject` never crosses the network, and the
    // token is released below whether or not the route resolved it.
    const minted = opts?.principal ? mintPrincipalToken(opts.principal) : null;
    if (minted) headers[PRINCIPAL_TOKEN_HEADER] = minted.token;
    let res;
    try {
      res = await this.opts.app.inject({
        method,
        url: qs ? `${path}${path.includes("?") ? "&" : "?"}${qs}` : path,
        headers,
        payload: opts?.body === undefined ? undefined : JSON.stringify(opts.body)
      });
    } finally {
      minted?.release();
    }
    let body: unknown = null;
    if (res.body) {
      try { body = JSON.parse(res.body); } catch { body = res.body; }
    }
    return { status: res.statusCode, body };
  }

  /**
   * A thrown upload answers as the daemon's own upload route's catch does: 413 UPLOAD_TOO_LARGE past the cap — the
   * refusal thrown bare or carried as a wrapper's `cause` (`isUploadTooLarge`), answered with its own message, never the
   * wrapper's — else 503 HOST_UNAVAILABLE, its cause logged here and never returned (it can name a host path), as
   * sendCommand treats a thrown request. Besides the cap, two things throw: the host socket gone, and a source stream
   * that fails mid-read (a `{path}` attachment's file hitting EIO, or truncated under it) — `countingLimit`
   * (agent-chat/service.ts) forwards the source's error into the body the host client is sending, which fails the
   * upload. A stream left unread is destroyed, never leaked.
   */
  async uploadAttachment(sessionId: string, meta: { name: string; type?: string }, bytes: Readable): Promise<{ status: number; value: unknown }> {
    if (!this.opts.agentChat) {
      bytes.destroy();
      return { status: 503, value: { code: "HOST_UNAVAILABLE", message: "The agent host is restarting." } };
    }
    try {
      return await this.opts.agentChat.uploadAttachment(sessionId, { name: meta.name, type: meta.type }, bytes);
    } catch (error) {
      bytes.destroy();
      if (isUploadTooLarge(error)) return { status: 413, value: { code: "UPLOAD_TOO_LARGE", message: new UploadTooLargeError().message } };
      console.error("[mcp] attachment upload failed", error);
      return { status: 503, value: { code: "HOST_UNAVAILABLE", message: "The attachment upload failed." } };
    }
  }

  async publishHtmlRender(request: HtmlRenderPublishRequest): Promise<DaemonOutcome<HtmlRenderReference>> {
    if (!this.opts.agentChat) return HOST_RESTARTING;
    try {
      return { ok: true, value: await this.opts.agentChat.publishHtmlRender(request) };
    } catch (error) {
      return visualRefusal(error);
    }
  }

  async previewHtmlRender(request: HtmlPreviewRequest): Promise<DaemonOutcome<HtmlPreview>> {
    if (!this.opts.agentChat) return HOST_RESTARTING;
    try {
      return { ok: true, value: await this.opts.agentChat.previewHtmlRender(request) };
    } catch (error) {
      return visualRefusal(error);
    }
  }

  /** Read at every call: `fsRoot` follows `PUT /api/config/daemon`. */
  listDirectory(path: string): Promise<ListFilesResult> {
    return new FsTools({ fsRoot: this.fsRoot, ...(this.opts.boxRegistry ? { boxes: this.opts.boxRegistry } : {}) }).listFiles(path);
  }

  readFileRange(path: string, opts: { offset?: number; maxBytes?: number }): Promise<ReadFileWindowResult> {
    return new FsTools({ fsRoot: this.fsRoot, ...(this.opts.boxRegistry ? { boxes: this.opts.boxRegistry } : {}) }).readFileWindow(path, opts);
  }

  chatImageRoots(threadId: string): ChatImageRoots {
    const baseDir = this.opts.baseDir;
    // A caller's thread id is the daemon's own, but it becomes a path segment here: nothing that could climb out.
    if (baseDir === undefined || !/^[A-Za-z0-9_-]+$/.test(threadId)) return { attachmentsDir: "", tempDirs: [] };
    return {
      attachmentsDir: agentChatThreadAttachmentsDir(baseDir, threadId),
      appDir: baseDir,
      // The daemon's TMPDIR, which its agent host and agents inherit, else `<appdir>/tmp`, which they get instead.
      tempDirs: [...new Set([tmpdir(), appTmpDir(baseDir)])]
    };
  }

  async chatAttachmentPath(threadId: string, attachmentId: string): Promise<string | null> {
    const agentChat = this.opts.agentChat;
    if (!agentChat?.attachmentPath) return null;
    try {
      return await agentChat.attachmentPath(threadId, attachmentId);
    } catch (error) {
      // The host's text can name a host path: logged, never returned.
      console.error("[mcp] attachment resolve failed", error);
      return null;
    }
  }

  // boxes: begin
  async boxWaitReady(boxId: string, timeoutMs: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxSummary>> {
    return this.opts.boxes ? this.opts.boxes.waitReady(boxId, timeoutMs, opts) : BOXES_UNWIRED;
  }

  async boxExec(boxId: string, request: BoxExecRequest, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxExecResult>> {
    return this.opts.boxes ? this.opts.boxes.exec(boxId, request, opts) : BOXES_UNWIRED;
  }

  async boxJobOutput(boxId: string, jobId: string, waitMs: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxJobOutput>> {
    return this.opts.boxes ? this.opts.boxes.jobOutput(boxId, jobId, waitMs, opts) : BOXES_UNWIRED;
  }

  async boxUpload(boxId: string, request: { localPath: string; remotePath: string }, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxTransferResult>> {
    return this.opts.boxes ? this.opts.boxes.upload(boxId, request, opts) : BOXES_UNWIRED;
  }

  async boxDownload(boxId: string, request: { remotePath: string; localPath: string }, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxTransferResult>> {
    return this.opts.boxes ? this.opts.boxes.download(boxId, request, opts) : BOXES_UNWIRED;
  }

  async boxReadChatFile(remotePath: string, maxBytes: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<{ bytes: Buffer }>> {
    return this.opts.boxes ? this.opts.boxes.readChatFile(remotePath, maxBytes, opts) : BOXES_UNWIRED;
  }

  async boxForwardPort(boxId: string, port: number, opts?: DaemonBoxCallOptions): Promise<DaemonOutcome<BoxForwardResult>> {
    return this.opts.boxes ? this.opts.boxes.forwardPort(boxId, port, opts) : BOXES_UNWIRED;
  }

  boxesOfChat(target: { projectPath: string; threadId?: string }): DaemonChatBox[] {
    const registry = this.opts.boxRegistry?.();
    if (!registry) return [];
    const location = registry.locate(target.projectPath);
    const records = location.kind === "box" && !GONE_STATES.has(location.record.state) ? [location.record] : [];
    if (target.threadId !== undefined) {
      records.push(...registry.list().filter((box) => box.purpose === "temporary" && box.threadId === target.threadId && !GONE_STATES.has(box.state)));
    }
    return records.map((record) => {
      const summary = registry.summary(record.id);
      return {
        boxId: record.id,
        label: summary?.project ? summary.project.name : summary ? `${summary.providerLabel} · ${summary.sizeLabel}` : record.name,
        // With no session source nothing counts as in use, so the card opens (fail closed).
        usesAccount: (accountId) => boxUsesAccount(record, accountId, this.opts.boxSessions?.() ?? [], registry)
      };
    });
  }
  // boxes: end

  // Devices: each operation acts for the principal's chat (`runDeviceTool`).
  private devices(): DeviceToolsPort | null {
    return this.opts.devices?.() ?? null;
  }

  devicesList(opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolList>> {
    return runDeviceTool(this.devices(), opts, (port, threadId) => port.toolList(threadId));
  }

  devicesPlanOpen(platform: DevicePlatform, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceOpenPlan>> {
    return runDeviceTool(this.devices(), opts, (port, threadId) => port.toolPlanOpen(threadId, platform));
  }

  deviceOpen(input: DeviceToolOpenInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolOpenResult>> {
    return runDeviceTool(this.devices(), opts, (port, threadId, signal) => port.toolOpen(threadId, input, signal));
  }

  deviceAction(device: string | undefined, input: DeviceActionInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolActionResult>> {
    return runDeviceTool(this.devices(), opts, (port, threadId, signal) => port.toolAction(threadId, device, input, signal));
  }

  deviceInstall(input: DeviceToolInstallInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolInstallResult>> {
    return runDeviceTool(this.devices(), opts, (port, threadId, signal) => port.toolInstall(threadId, input, signal));
  }

  deviceClose(input: DeviceToolCloseInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<{ lease: DeviceLeaseSummary }>> {
    return runDeviceTool(this.devices(), opts, (port, threadId) => port.toolClose(threadId, input));
  }

  deviceForward(input: DeviceToolForwardInput, opts?: DeviceCallOptions): Promise<DaemonOutcome<DeviceToolForwardResult>> {
    return runDeviceTool(this.devices(), opts, (port, threadId) => port.toolForward(threadId, input));
  }

  /**
   * The action route's own handler (`desktopRoutes.actions`: the manager's `runAction`, which
   * validates the body) with the call's signal, its refusals as that route sends them. Through the
   * route when no manager is wired here.
   */
  async desktopAction(desktopId: string, request: DesktopActionRequest, opts?: DaemonDesktopCallOptions): Promise<DaemonResponse> {
    const desktops = this.opts.desktops?.();
    if (!desktops) return this.request("POST", desktopRoutes.actions(desktopId), { body: request, ...(opts?.principal ? { principal: opts.principal } : {}) });
    try {
      return { status: 200, body: await desktops.runAction(desktopId, request, opts?.signal) };
    } catch (error) {
      if (error instanceof DesktopError) return { status: error.status, body: { code: error.code, message: error.message } };
      return { status: 500, body: { code: "DESKTOP_ERROR", message: error instanceof Error ? error.message : "Desktop operation failed." } };
    }
  }

  // GPT Image: acts for the principal's chat (`runGptImageTool`).
  generateImage(input: GptImageToolInput, opts?: GptImageCallOptions): Promise<DaemonOutcome<GptImageToolResult>> {
    return runGptImageTool(this.opts.gptImage?.() ?? null, input, opts);
  }

  // Secrets: only for an agent principal's own chat.
  private secretRunsFor(opts: DaemonSecretRunOptions | undefined): { port: SecretRunsToolPort; threadId: string; projectPath: string } | DaemonOutcome<never> {
    const port = this.opts.secretRuns?.() ?? null;
    if (!port) return { ok: false, code: "SECRETS_UNAVAILABLE", message: "Secrets management is off or not available here. The owner turns it on in Settings → Plugins." };
    const principal = opts?.principal;
    if (principal?.kind !== "agent") return { ok: false, code: "PERMISSION_DENIED", message: "Commands with secrets are run by agent chats only." };
    return { port, threadId: principal.threadId, projectPath: principal.projectPath };
  }

  async secretRunStart(request: { body: unknown; approved?: { remember: boolean } }, opts?: DaemonSecretRunOptions): Promise<DaemonOutcome<SecretRunSummary>> {
    const bound = this.secretRunsFor(opts);
    if ("ok" in bound) return bound;
    return bound.port.start({ threadId: bound.threadId, projectPath: bound.projectPath, body: request.body, ...(request.approved ? { approved: { remember: request.approved.remember } } : {}) });
  }

  async secretRunRead(runId: string, waitMs: number, opts?: DaemonSecretRunOptions): Promise<DaemonOutcome<SecretRunSummary>> {
    const bound = this.secretRunsFor(opts);
    if ("ok" in bound) return bound;
    return bound.port.read(runId, bound.threadId, waitMs, opts?.signal);
  }

  async secretRunCancel(runId: string, opts?: DaemonSecretRunOptions): Promise<DaemonOutcome<SecretRunSummary>> {
    const bound = this.secretRunsFor(opts);
    if ("ok" in bound) return bound;
    return bound.port.cancel(runId, bound.threadId);
  }

  // Machines: only for an agent principal's own chat.
  async machineWakeApproved(machineId: string, opts?: DaemonMachineCallOptions): Promise<DaemonOutcome<WakeMachineResponse>> {
    const port = this.opts.machines?.() ?? null;
    if (!port) return { ok: false, code: "MACHINES_UNAVAILABLE", message: "Waking machines is not available here." };
    const principal = opts?.principal;
    if (principal?.kind !== "agent") return { ok: false, code: "PERMISSION_DENIED", message: "Waking a machine after its card is for agent chats only." };
    try {
      return await port.wakeApproved(machineId, principal.threadId);
    } catch (error) {
      console.error("[machines] an approved wake failed", error instanceof Error ? error.message : String(error));
      return { ok: false, code: "INTERNAL", message: "The wake failed." };
    }
  }

  subscribe(listener: (event: EventMessage) => void): () => void {
    // `Broadcaster.publish` drops a sink whose `send` throws — never throw here.
    const sink = { send: (data: string) => { try { listener(JSON.parse(data) as EventMessage); } catch { /* ignore */ } } };
    this.opts.broadcaster.add(sink);
    return () => this.opts.broadcaster.remove(sink);
  }
}

/**
 * `api` with every request acting for `principal` (the catalog executor's per-call binding): each
 * `request` mints its own nonce. The binding is FORCED: a `principal` a tool passes is replaced,
 * so only the executor ever decides who a tool's request acts for.
 */
export function withPrincipal(api: DaemonApi, principal: CallerPrincipal): DaemonApi {
  return {
    request: (method, path, opts) => api.request(method, path, { ...opts, principal }),
    uploadAttachment: (sessionId, meta, bytes) => api.uploadAttachment(sessionId, meta, bytes),
    subscribe: (listener) => api.subscribe(listener),
    publishHtmlRender: (request) => api.publishHtmlRender(request),
    previewHtmlRender: (request) => api.previewHtmlRender(request),
    ...(api.listDirectory ? { listDirectory: (path: string) => api.listDirectory!(path) } : {}),
    ...(api.readFileRange ? { readFileRange: (path: string, opts: { offset?: number; maxBytes?: number }) => api.readFileRange!(path, opts) } : {}),
    ...(api.chatImageRoots ? { chatImageRoots: (threadId: string) => api.chatImageRoots!(threadId) } : {}),
    ...(api.chatAttachmentPath ? { chatAttachmentPath: (threadId: string, attachmentId: string) => api.chatAttachmentPath!(threadId, attachmentId) } : {}),
    // boxes: each box operation acts for the bound principal too (a tool cannot choose another).
    ...(api.boxWaitReady ? { boxWaitReady: (boxId: string, timeoutMs: number, opts?: DaemonBoxCallOptions) => api.boxWaitReady!(boxId, timeoutMs, { ...opts, principal }) } : {}),
    ...(api.boxExec ? { boxExec: (boxId: string, request: BoxExecRequest, opts?: DaemonBoxCallOptions) => api.boxExec!(boxId, request, { ...opts, principal }) } : {}),
    ...(api.boxJobOutput ? { boxJobOutput: (boxId: string, jobId: string, waitMs: number, opts?: DaemonBoxCallOptions) => api.boxJobOutput!(boxId, jobId, waitMs, { ...opts, principal }) } : {}),
    ...(api.boxUpload ? { boxUpload: (boxId: string, request: { localPath: string; remotePath: string }, opts?: DaemonBoxCallOptions) => api.boxUpload!(boxId, request, { ...opts, principal }) } : {}),
    ...(api.boxDownload ? { boxDownload: (boxId: string, request: { remotePath: string; localPath: string }, opts?: DaemonBoxCallOptions) => api.boxDownload!(boxId, request, { ...opts, principal }) } : {}),
    ...(api.boxReadChatFile
      ? { boxReadChatFile: (remotePath: string, maxBytes: number, opts?: DaemonBoxCallOptions) => api.boxReadChatFile!(remotePath, maxBytes, { ...opts, principal }) }
      : {}),
    ...(api.boxesOfChat ? { boxesOfChat: (target: { projectPath: string; threadId?: string }) => api.boxesOfChat!(target) } : {}),
    ...(api.boxForwardPort ? { boxForwardPort: (boxId: string, port: number, opts?: DaemonBoxCallOptions) => api.boxForwardPort!(boxId, port, { ...opts, principal }) } : {}),
    // Devices: each device operation acts for the bound principal's chat too.
    ...(api.devicesList ? { devicesList: (opts?: DeviceCallOptions) => api.devicesList!({ ...opts, principal }) } : {}),
    ...(api.devicesPlanOpen ? { devicesPlanOpen: (platform: DevicePlatform, opts?: DeviceCallOptions) => api.devicesPlanOpen!(platform, { ...opts, principal }) } : {}),
    ...(api.deviceOpen ? { deviceOpen: (input: DeviceToolOpenInput, opts?: DeviceCallOptions) => api.deviceOpen!(input, { ...opts, principal }) } : {}),
    ...(api.deviceAction
      ? { deviceAction: (device: string | undefined, input: DeviceActionInput, opts?: DeviceCallOptions) => api.deviceAction!(device, input, { ...opts, principal }) }
      : {}),
    ...(api.deviceInstall ? { deviceInstall: (input: DeviceToolInstallInput, opts?: DeviceCallOptions) => api.deviceInstall!(input, { ...opts, principal }) } : {}),
    ...(api.deviceClose ? { deviceClose: (input: DeviceToolCloseInput, opts?: DeviceCallOptions) => api.deviceClose!(input, { ...opts, principal }) } : {}),
    ...(api.deviceForward ? { deviceForward: (input: DeviceToolForwardInput, opts?: DeviceCallOptions) => api.deviceForward!(input, { ...opts, principal }) } : {}),
    // Desktops: the action acts for the bound principal too.
    ...(api.desktopAction
      ? { desktopAction: (desktopId: string, request: DesktopActionRequest, opts?: DaemonDesktopCallOptions) => api.desktopAction!(desktopId, request, { ...opts, principal }) }
      : {}),
    // GPT Image: the generation acts for the bound principal's chat too.
    ...(api.generateImage ? { generateImage: (input: GptImageToolInput, opts?: GptImageCallOptions) => api.generateImage!(input, { ...opts, principal }) } : {}),
    // Machines: the approved wake acts for the bound principal's chat too.
    ...(api.machineWakeApproved ? { machineWakeApproved: (machineId: string, opts?: DaemonMachineCallOptions) => api.machineWakeApproved!(machineId, { ...opts, principal }) } : {}),
    // Secrets: the runs act for the bound principal's chat too.
    ...(api.secretRunStart ? { secretRunStart: (request: { body: unknown; approved?: { remember: boolean } }, opts?: DaemonSecretRunOptions) => api.secretRunStart!(request, { ...opts, principal }) } : {}),
    ...(api.secretRunRead ? { secretRunRead: (runId: string, waitMs: number, opts?: DaemonSecretRunOptions) => api.secretRunRead!(runId, waitMs, { ...opts, principal }) } : {}),
    ...(api.secretRunCancel ? { secretRunCancel: (runId: string, opts?: DaemonSecretRunOptions) => api.secretRunCancel!(runId, { ...opts, principal }) } : {}),
    get fsRoot() { return api.fsRoot; },
    get workspacesDir() { return api.workspacesDir; }
  };
}
