/**
 * Secrets management in the running daemon: the store (`service.ts`), the run engine (`runs.ts`),
 * the owner's routes (`routes.ts`) and the run port behind `DaemonApi.secretRun*` (the catalog tools).
 *
 * The plugin switch (`SECRET_FILES_PLUGIN_ID`, shared with the secret-file vaults) is followed live:
 * while it is off every change is refused, no run starts (the port is null: the tools answer
 * SECRETS_UNAVAILABLE), and the running runs are stopped. Machines are the owner's paired machines
 * an agent may use for commands: visible to agents, Commands on, paired and connected now.
 */

import type { FastifyInstance } from "fastify";

import { SECRET_FILES_PLUGIN_ID, SECRETS_CHANGED, SECRETS_CHANNEL, type PluginsResponse, type SecretRunSummary } from "@orquester/api";

import type { Broadcaster } from "../broadcaster.ts";
import type { BoxHub } from "../boxes/contracts.ts";
import type { GitService } from "../git.ts";
import type { MachineRegistry } from "../machines/registry.ts";
import type { DaemonOutcome, SecretRunsToolPort } from "../mcp/daemon-api.ts";
import type { PluginsService } from "../plugins/plugins-service.ts";
import { agentProjectPath, registerSecretsRoutes } from "./routes.ts";
import { SecretRuns, type SecretRunMachineLookup, type SecretRunMachinesPort } from "./runs.ts";
import { SecretsService, toSecretsError, type SecretsLogger } from "./service.ts";

export interface DaemonSecretsDeps {
  /** `secretsStorePath(baseDir)`. */
  file: string;
  workspacesDir: () => string;
  fsRoot: () => string;
  git: Pick<GitService, "remoteUrl" | "topLevel">;
  plugins: Pick<PluginsService, "get" | "events">;
  broadcaster: Pick<Broadcaster, "publish">;
  /** The machines registry and the box links (read per call: both exist before any run). */
  machines: () => { registry: Pick<MachineRegistry, "get" | "list">; hub: Pick<BoxHub, "get" | "onConnectionChange"> } | null;
  /** The plugin was turned on or off after `start`: the run tools' advertisement follows. */
  toolsChanged?: () => void;
  logger?: SecretsLogger & { warn(message: string): void };
}

export interface DaemonSecrets {
  service: SecretsService;
  runs: SecretRuns;
  /** The run port behind `DaemonApi.secretRun*`; null while the plugin is off. */
  toolPort(): SecretRunsToolPort | null;
  /** Load the store and start following the plugin switch. */
  start(): Promise<void>;
  registerRoutes(app: FastifyInstance): void;
  chatClosed(threadId: string): void;
  stop(): Promise<void>;
}

function outcome<T>(run: () => Promise<T> | T): Promise<DaemonOutcome<T>> {
  return Promise.resolve()
    .then(run)
    .then(
      (value) => ({ ok: true as const, value }),
      (error: unknown) => {
        const mapped = toSecretsError(error);
        return { ok: false as const, code: mapped.code, message: mapped.message };
      }
    );
}

export function createDaemonSecrets(deps: DaemonSecretsDeps): DaemonSecrets {
  const logger = deps.logger ?? console;
  let enabled = false;
  const service = new SecretsService({
    file: deps.file,
    workspacesDir: deps.workspacesDir,
    fsRoot: deps.fsRoot,
    git: deps.git,
    enabled: () => enabled,
    machineName: (machineId) => deps.machines()?.registry.get(machineId)?.name,
    publish: (payload) => deps.broadcaster.publish(SECRETS_CHANNEL, SECRETS_CHANGED, payload),
    logger
  });
  const machinesPort: SecretRunMachinesPort = {
    forRun(machineId, threadId): SecretRunMachineLookup {
      const wired = deps.machines();
      if (!wired) return { ok: false, status: 409, code: "MACHINE_UNAVAILABLE", message: "Machines are not available right now." };
      // As the agent sees it: a Hidden machine is unknown, exactly like one that does not exist.
      const machine = wired.registry.get(machineId, { kind: "agent", threadId });
      if (!machine || machine.self === true) return { ok: false, status: 404, code: "MACHINE_NOT_FOUND", message: "No such machine (list_machines shows the ones you may use)." };
      if (!machine.capabilities.commands) {
        return { ok: false, status: 409, code: "MACHINE_UNAVAILABLE", message: `${machine.name} does not allow commands (Settings → Machines → Commands and SSH).` };
      }
      if (machine.boxId === null) {
        return { ok: false, status: 409, code: "MACHINE_UNAVAILABLE", message: `${machine.name} is not paired with Orquester, so commands cannot run there. The owner pairs it in Settings → Machines.` };
      }
      const connection = wired.hub.get(machine.boxId);
      if (!connection || !connection.connected) {
        return { ok: false, status: 409, code: "MACHINE_UNAVAILABLE", message: `${machine.name} is not connected right now (state ${machine.state}). wake_machine can turn it on when it is asleep.` };
      }
      return { ok: true, name: machine.name, connection };
    },
    name: (machineId) => deps.machines()?.registry.get(machineId)?.name
  };
  const runs = new SecretRuns({
    secrets: service,
    machines: () => machinesPort,
    // Run processes left on a machine (a stop that could not reach it, an earlier daemon's runs) are stopped when it connects.
    links: {
      connected: () => {
        const wired = deps.machines();
        if (!wired) return [];
        return wired.registry
          .list()
          .machines.flatMap((machine) => (machine.boxId !== null ? [wired.hub.get(machine.boxId)] : []))
          .filter((connection): connection is NonNullable<typeof connection> => connection !== undefined && connection.connected);
      },
      onConnect: (listener) => {
        const wired = deps.machines();
        if (!wired) return () => {};
        return wired.hub.onConnectionChange((boxId, connected) => {
          const connection = connected ? wired.hub.get(boxId) : undefined;
          if (connection) listener(connection);
        });
      }
    },
    logger
  });

  const toolPort: SecretRunsToolPort = {
    start: (input) =>
      outcome<SecretRunSummary>(() =>
        runs.start({
          threadId: input.threadId,
          projectPath: agentProjectPath(deps.workspacesDir(), input.projectPath),
          body: input.body,
          ...(input.approved ? { approved: input.approved } : {})
        })
      ),
    read: (runId, threadId, waitMs, signal) => outcome(() => runs.read(runId, threadId, waitMs, signal)),
    cancel: (runId, threadId) => outcome(() => runs.cancel(runId, threadId))
  };

  const onPlugins = (response: PluginsResponse): void => {
    const now = response.plugins.some((plugin) => plugin.id === SECRET_FILES_PLUGIN_ID && plugin.enabled);
    if (enabled && !now) runs.stopAll("Secrets management was turned off.");
    const changed = enabled !== now;
    enabled = now;
    if (changed) deps.toolsChanged?.();
  };

  return {
    service,
    runs,
    toolPort: () => (enabled ? toolPort : null),
    async start() {
      await service.load();
      deps.plugins.events.on("changed", onPlugins);
      try {
        enabled = (await deps.plugins.get(SECRET_FILES_PLUGIN_ID)).enabled;
      } catch (error) {
        logger.error(`secrets: the plugin state could not be read (${error instanceof Error ? error.name : "unknown error"})`);
      }
    },
    registerRoutes(app) {
      registerSecretsRoutes(app, { service, workspacesDir: deps.workspacesDir, logger });
    },
    chatClosed: (threadId) => runs.chatClosed(threadId),
    async stop() {
      deps.plugins.events.off("changed", onPlugins);
      await runs.shutdown();
      await service.flush();
    }
  };
}
