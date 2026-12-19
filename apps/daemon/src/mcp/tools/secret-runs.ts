/**
 * Catalog family `secrets` (Secrets management): `list_secrets`, `run_with_secrets`,
 * `get_secret_run`, `cancel_secret_run` — chat-only. Agents use the owner's named secrets without
 * reading them: Orquester runs the command with each secret in its environment, on the Orquester
 * host or one of the owner's paired machines, and answers its output with every value masked.
 *
 * - A command every named secret allows on that target (the owner's allowed commands, Secrets
 *   panel) runs without a card: `scope` finds it allowed (`resolved.tier: "act"`), and the daemon
 *   checks it again when it starts the run (the authority: `secrets/runs.ts`).
 * - Any other command is Admin, family `secrets`: a card in every permission mode that shows the
 *   command, the secrets, the machine and the plain variables; never a grant. "Always allow" on the
 *   card (`rememberOption`) adds the exact command to each secret's allowed commands for that target.
 * - A workflow-owned chat cannot raise the card (`ADMIN_NOT_AVAILABLE`): it runs allowed commands only.
 *
 * Everything goes through `DaemonApi` (D-1): the list route, and the run operations
 * (`secretRunStart` / `secretRunRead` / `secretRunCancel`, bound to the calling chat's principal).
 */

import { basename, join } from "node:path";
import { z } from "zod";

import {
  machineRoutes,
  secretAllowedCommandAllows,
  secretsRoutes,
  SECRET_COMMAND_MAX_CHARS,
  SECRET_RUN_DEFAULT_TIMEOUT_MINUTES,
  SECRET_RUN_MAX_ENV,
  SECRET_RUN_MAX_SECRETS,
  SECRET_RUN_MAX_TIMEOUT_MINUTES,
  SECRET_RUN_OUTPUT_TAIL_BYTES,
  type ApprovalPreviewSection,
  type MachineResponse,
  type SecretRunSummary,
  type SecretsListResponse,
  type SecretSummary
} from "@orquester/api";

import { defineTool, MUTATING, READ_ONLY, type AnyOrquesterTool, type ApprovalPreview, type ScopeClaim, type ScopeContext, type ThreadCaller } from "../catalog/contract.ts";
import type { DaemonApi } from "../daemon-api.ts";
import { daemonError, ToolError } from "../errors.ts";

const HOST_NAME = "Orquester host";
/** How long run_with_secrets waits for the run to end by default, in seconds. */
const DEFAULT_START_WAIT_SECONDS = 20;
const MAX_WAIT_SECONDS = 600;

const SECRET_NAME = z
  .string()
  .regex(/^[A-Z_][A-Z0-9_]{0,127}$/, "a secret name from list_secrets (capital letters, digits and _)");

function threadOf(caller: ScopeContext["caller"], tool: string): ThreadCaller {
  if (caller.kind !== "thread") throw new ToolError("TOOL_NOT_FOUND", `${tool} is a chat tool.`);
  return caller;
}

/** The caller's project as secrets store it (`<workspacesDir>/<workspace>/<project>`), or null. */
function storedProject(api: DaemonApi, caller: ThreadCaller): string | null {
  return caller.projectPath && caller.workspace ? join(api.workspacesDir, caller.workspace, basename(caller.projectPath)) : null;
}

async function listFor(api: DaemonApi): Promise<SecretsListResponse> {
  const res = await api.request("GET", secretsRoutes.list);
  if (res.status >= 400) throw daemonError(res);
  return res.body as SecretsListResponse;
}

/**
 * The secrets `names` resolve to for the caller, as the daemon resolves them (`resolveForRun`): the
 * project's own folder first, then its repo's, then the global one. Null for a name none answers.
 */
function resolveNames(list: SecretsListResponse, names: readonly string[], project: string | null): (SecretSummary | null)[] {
  return names.map((name) => {
    const candidates = list.secrets.filter((secret) => secret.name === name);
    return (
      (project !== null ? candidates.find((secret) => secret.projectPath === project) : undefined) ??
      candidates.find((secret) => secret.projectPath !== null) ??
      candidates.find((secret) => secret.projectPath === null) ??
      null
    );
  });
}

function runView(run: SecretRunSummary): Record<string, unknown> {
  return {
    run_id: run.runId,
    status: run.status,
    ...(run.exitCode !== null ? { exit_code: run.exitCode } : {}),
    ...(run.signal !== null ? { signal: run.signal } : {}),
    machine: run.machineName,
    ...(run.machineId !== null ? { machine_id: run.machineId } : {}),
    secrets: run.secrets,
    started_at: run.startedAt,
    ...(run.finishedAt !== null ? { finished_at: run.finishedAt } : { stops_at: run.deadlineAt }),
    output: run.output,
    output_bytes: run.outputBytes,
    ...(run.outputBytes > SECRET_RUN_OUTPUT_TAIL_BYTES ? { output_truncated: true } : {}),
    ...(run.problem ? { problem: run.problem } : {}),
    ...(run.status === "running" ? { note: "Still running: get_secret_run with wait_seconds waits for it to end; cancel_secret_run stops it." } : {})
  };
}

function metadataScope(ctx: ScopeContext, writes: boolean): ScopeClaim {
  return { projects: [], sessions: ctx.caller.kind === "thread" ? [ctx.caller.threadId] : [], self: "allow", reads: "metadata", writes, causesTurnIn: [] };
}

// ---------------------------------------------------------------------------
// list_secrets
// ---------------------------------------------------------------------------

const listSecrets = defineTool({
  name: "list_secrets",
  title: "List the secrets you can use",
  description:
    "The owner's secrets this chat can use with run_with_secrets: this project's and the global ones, by NAME only (you never get a value), each with the commands the owner allowed to receive it. A run matching one (command, machine, cwd, and env names among env_names) goes without asking; any other waits for the owner's approval card. `*` matches any text unless literal.",
  input: {},
  audiences: ["chat"],
  toolset: "secrets",
  tier: "read",
  scope: async (_args, ctx) => metadataScope(ctx, false),
  annotations: READ_ONLY,
  resultKind: "json",
  async run(_args, { api, caller }) {
    threadOf(caller, "list_secrets");
    const list = await listFor(api);
    const secrets = list.secrets.map((secret) => ({
      name: secret.name,
      scope: secret.projectPath === null ? "global" : "project",
      ...(secret.short ? { not_masked: "Its value is too short to be masked in output." } : {}),
      allowed_commands: secret.allowed.map((entry) => ({
        command: entry.command,
        machine: entry.machineId === null ? HOST_NAME : (entry.machineName ?? entry.machineId),
        ...(entry.machineId !== null ? { machine_id: entry.machineId } : {}),
        ...(entry.cwd !== null ? { cwd: entry.cwd } : {}),
        ...(entry.envNames.length > 0 ? { env_names: entry.envNames } : {}),
        ...(entry.exact ? { literal: true } : {})
      }))
    }));
    return secrets.length > 0
      ? { secrets }
      : { secrets, note: "No secrets yet. The owner adds them in the Secrets panel (right sidebar); never ask for a secret in chat." };
  }
});

// ---------------------------------------------------------------------------
// run_with_secrets
// ---------------------------------------------------------------------------

const runInput = {
  secrets: z.array(SECRET_NAME).min(1).max(SECRET_RUN_MAX_SECRETS).describe("Secret names from list_secrets; each becomes an environment variable of that name."),
  command: z.string().min(1).max(SECRET_COMMAND_MAX_CHARS).describe("bash (login shell on machines; on the host no profile, the server's PATH); PowerShell on Windows. Read each secret as \"$NAME\"; never write a value."),
  machine_id: z.string().trim().min(1).max(200).optional().describe("A machine from list_machines (paired, Commands on); omit for the Orquester host."),
  cwd: z.string().min(1).max(4096).optional().describe("Host: inside this chat's project (default its root). Machine: an absolute path (default home)."),
  env: z
    .record(z.string().max(16 * 1024))
    .optional()
    .describe(`Plain env vars (max ${SECRET_RUN_MAX_ENV}; PATH, LD_*, NODE_OPTIONS… refused). Put values that change between runs here to keep the command text fixed.`),
  timeout_minutes: z.number().int().min(1).max(SECRET_RUN_MAX_TIMEOUT_MINUTES).optional().describe(`Stopped after this many minutes (default ${SECRET_RUN_DEFAULT_TIMEOUT_MINUTES}).`),
  wait_seconds: z.number().int().min(0).max(MAX_WAIT_SECONDS).optional().describe(`Wait up to this long for it to end (default ${DEFAULT_START_WAIT_SECONDS}); it keeps running after: get_secret_run.`),
  reason: z.string().max(300).optional().describe("Why, for the owner's approval card.")
};

type RunArgs = z.infer<z.ZodObject<typeof runInput>>;

interface RunCheck {
  /** Every name resolves and every secret allows this command on this target. */
  allowed: boolean;
  names: string[];
  missing: string[];
  machineName: string;
}

async function checkRun(args: RunArgs, ctx: ScopeContext): Promise<RunCheck> {
  const caller = threadOf(ctx.caller, "run_with_secrets");
  const list = await listFor(ctx.api);
  const names = [...new Set(args.secrets)];
  const project = storedProject(ctx.api, caller);
  const resolved = resolveNames(list, names, project);
  const missing = names.filter((_name, index) => resolved[index] === null);
  const machineId = args.machine_id ?? null;
  let machineName = HOST_NAME;
  if (machineId !== null) {
    const res = await ctx.api.request("GET", machineRoutes.machine(machineId));
    if (res.status >= 400) throw daemonError(res);
    machineName = (res.body as MachineResponse).machine.name;
  }
  // The engine's own rule (`SecretsService.allows`): it checks again when it starts the run.
  const shape = { command: args.command, machineId, cwd: args.cwd ?? null, envNames: Object.keys(args.env ?? {}), projectPath: project };
  const allowed =
    missing.length === 0 &&
    resolved.every((secret) => {
      const viaRepo = secret!.projectPath !== null && secret!.projectPath !== project;
      return secret!.allowed.some((entry) => secretAllowedCommandAllows(entry, shape, viaRepo));
    });
  return { allowed, names, missing, machineName };
}

function runCard(args: RunArgs, check: RunCheck, caller: ThreadCaller): ApprovalPreview {
  const names = check.names.join(", ");
  const sections: ApprovalPreviewSection[] = [
    {
      kind: "fields",
      title: "The run",
      rows: [
        { label: "Secrets", value: names },
        { label: "Runs on", value: check.machineName },
        { label: "Directory", value: args.cwd ?? (args.machine_id ? "The machine user's home" : "The project folder") },
        { label: "Time limit", value: `${args.timeout_minutes ?? SECRET_RUN_DEFAULT_TIMEOUT_MINUTES} minutes` }
      ]
    },
    { kind: "code", title: "Command", language: "bash", text: args.command }
  ];
  const env = Object.entries(args.env ?? {});
  if (env.length > 0) sections.push({ kind: "fields", title: "Plain variables", rows: env.map(([label, value]) => ({ label, value })) });
  sections.push({
    kind: "text",
    title: "What happens",
    text: `The command gets ${check.names.length === 1 ? "the secret" : "each secret"} as an environment variable and runs in the background; its output comes back to the agent with every value masked. The agent never sees a value, but a command can still send one somewhere: approve only a command you trust.`
  });
  if (caller.exchange !== null) {
    sections.push({ kind: "warning", level: "caution", text: "Another agent started this turn: nobody may be watching this chat. Unanswered, the card is denied after 30 minutes." });
  }
  return {
    title: `Run a command with ${names} on ${check.machineName}`,
    scopeLabel: check.machineName,
    sections,
    ungrantable: true,
    rememberOption: {
      label: "Always allow",
      hint: `Approve, and let exactly this command — in this directory, with these variable names — use ${names} on ${check.machineName} from now on without asking. Edit or remove it in the Secrets panel.`
    }
  };
}

function runBody(args: RunArgs): Record<string, unknown> {
  return {
    secrets: [...new Set(args.secrets)],
    command: args.command,
    machineId: args.machine_id ?? null,
    ...(args.cwd !== undefined ? { cwd: args.cwd } : {}),
    ...(args.env !== undefined ? { env: args.env } : {}),
    ...(args.timeout_minutes !== undefined ? { timeoutMinutes: args.timeout_minutes } : {})
  };
}

const runWithSecrets = defineTool({
  name: "run_with_secrets",
  title: "Run a command with secrets",
  description:
    "Run a command that needs the owner's secrets (passwords, keys, tokens) without seeing them: each named secret becomes an environment variable of the command, on the Orquester host or a paired machine, and its output comes back with every value masked as «secret:NAME». A command the owner allowed (list_secrets) runs at once; any other waits for their approval card. Runs in the background: waits wait_seconds, then get_secret_run. Keep the command text identical between runs (changing values in env). Never print, decode or copy a secret out.",
  input: runInput,
  audiences: ["chat"],
  toolset: "secrets",
  tier: (_args, scope) => scope.resolved?.tier ?? "admin",
  adminFamily: "secrets",
  async scope(args, ctx) {
    const claim = metadataScope(ctx, true);
    if (ctx.caller.kind !== "thread") return claim;
    try {
      const check = await checkRun(args, ctx);
      // Allowed, or a name that resolves to nothing (the run refuses it, no card for it).
      if (check.allowed || check.missing.length > 0) return { ...claim, resolved: { tier: "act" } };
      return claim;
    } catch {
      // An unknown or unusable machine, an unreadable list: no card; the start names the refusal.
      return { ...claim, resolved: { tier: "act" } };
    }
  },
  async approval(args, ctx) {
    const caller = threadOf(ctx.caller, "run_with_secrets");
    const check = await checkRun(args, ctx);
    return runCard(args, check, caller);
  },
  annotations: { ...MUTATING, openWorldHint: true },
  resultKind: "json",
  async run(args, { api, caller, approval, signal }) {
    threadOf(caller, "run_with_secrets");
    if (!api.secretRunStart || !api.secretRunRead) throw new ToolError("SECRETS_UNAVAILABLE", "Commands with secrets are not available here.");
    const approved = approval?.outcome === "approved" ? { remember: approval.remember === true } : undefined;
    const started = await api.secretRunStart({ body: runBody(args), ...(approved ? { approved } : {}) }, { signal });
    if (!started.ok) throw new ToolError(started.code, started.message);
    let run = started.value;
    const wait = (args.wait_seconds ?? DEFAULT_START_WAIT_SECONDS) * 1000;
    if (run.status === "running" && wait > 0 && !signal.aborted) {
      const read = await api.secretRunRead(run.runId, wait, { signal });
      if (read.ok) run = read.value;
    }
    const remembered =
      started.value.remembered === true
        ? { remembered: "The owner allowed this command for these secrets: run exactly the same way (command, machine, directory, variable names), it runs without asking." }
        : started.value.remembered === false
          ? { remembered_not_kept: "The owner chose Always allow, but it could not be kept for every secret; the next run may ask again." }
          : {};
    return { ...runView(run), ...remembered };
  }
});

// ---------------------------------------------------------------------------
// get_secret_run / cancel_secret_run
// ---------------------------------------------------------------------------

const getSecretRun = defineTool({
  name: "get_secret_run",
  title: "Read a run with secrets",
  description: "A run_with_secrets run of this chat: status, exit code and the masked output tail. wait_seconds waits (up to 600) for it to end first.",
  input: {
    run_id: z.string().trim().min(1).max(200).describe("run_id from run_with_secrets."),
    wait_seconds: z.number().int().min(0).max(MAX_WAIT_SECONDS).optional().describe("Wait up to this long for it to end (default 0).")
  },
  audiences: ["chat"],
  toolset: "secrets",
  tier: "read",
  scope: async (_args, ctx) => metadataScope(ctx, false),
  annotations: READ_ONLY,
  resultKind: "json",
  async run(args, { api, caller, signal }) {
    threadOf(caller, "get_secret_run");
    if (!api.secretRunRead) throw new ToolError("SECRETS_UNAVAILABLE", "Commands with secrets are not available here.");
    const read = await api.secretRunRead(args.run_id, (args.wait_seconds ?? 0) * 1000, { signal });
    if (!read.ok) throw new ToolError(read.code, read.message);
    return runView(read.value);
  }
});

const cancelSecretRun = defineTool({
  name: "cancel_secret_run",
  title: "Stop a run with secrets",
  description: "Stop a running run_with_secrets run of this chat (SIGTERM to everything it started, then SIGKILL). Answers the run as it ends.",
  input: { run_id: z.string().trim().min(1).max(200).describe("run_id from run_with_secrets.") },
  audiences: ["chat"],
  toolset: "secrets",
  tier: "act",
  planSafe: false,
  scope: async (_args, ctx) => metadataScope(ctx, true),
  annotations: { ...MUTATING, destructiveHint: true },
  resultKind: "json",
  async run(args, { api, caller }) {
    threadOf(caller, "cancel_secret_run");
    if (!api.secretRunCancel) throw new ToolError("SECRETS_UNAVAILABLE", "Commands with secrets are not available here.");
    const cancelled = await api.secretRunCancel(args.run_id);
    if (!cancelled.ok) throw new ToolError(cancelled.code, cancelled.message);
    return runView(cancelled.value);
  }
});

export const secretRunsFamily: readonly AnyOrquesterTool[] = [listSecrets, runWithSecrets, getSecretRun, cancelSecretRun];
