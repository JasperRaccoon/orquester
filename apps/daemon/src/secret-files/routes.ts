import type { FastifyInstance, FastifyReply } from "fastify";
import {
  secretFilesRoutes,
  type SecretFileCandidatesResponse,
  type SecretFileCompareResponse,
  type SecretVaultResponse,
  type SecretVaultsResponse
} from "@orquester/api";
import { USER_PRINCIPAL } from "@orquester/api/agent-chat";
import { type SecretFilesLogger, type SecretFilesService, SecretFilesError, actorOf, toSecretFilesError } from "./service.ts";

export interface SecretFilesRoutesDeps {
  /** The one shared service: both transports register against the same instance. */
  service: SecretFilesService;
  logger?: SecretFilesLogger;
}

type VaultQuery = { workspace?: unknown; repoKey?: unknown };

/**
 * `/api/secret-files/*` (paths from `secretFilesRoutes`). Both transports,
 * behind the same bearer hook as every `/api` route — no `?token=` exemption. Every refusal is
 * `{ code, message }` with a {@link SecretFilesError} code and status; a message never quotes file
 * content, and an unexpected error answers a fixed message (only its name is logged).
 *
 * Reads (list, vault, candidates, compare) answer while the plugin is off; every mutation answers
 * 409 `SECRET_FILES_DISABLED` then. Who pushes is `request.principal` (server-stamped): an in-chat
 * agent's version is stamped with its thread.
 */
export function registerSecretFilesRoutes(app: FastifyInstance, deps: SecretFilesRoutesDeps): void {
  const { service } = deps;
  const logger = deps.logger ?? console;
  const fail = (reply: FastifyReply, error: unknown): FastifyReply => {
    const mapped = toSecretFilesError(error);
    if (!(error instanceof SecretFilesError) && mapped.code === "SECRET_FILES_ERROR") {
      logger.error(`secret-files: a request failed (${error instanceof Error ? error.name : typeof error})`);
    }
    return reply.code(mapped.status).send({ code: mapped.code, message: mapped.message });
  };

  /** What a route answers: `run`'s value, or its rejection through {@link fail}. */
  const answer = async <T>(reply: FastifyReply, run: () => Promise<T>): Promise<T | void> => {
    try {
      return await run();
    } catch (error) {
      return fail(reply, error);
    }
  };

  app.get(secretFilesRoutes.list, (_request, reply) => answer<SecretVaultsResponse>(reply, () => service.list()));

  app.get<{ Querystring: VaultQuery }>(secretFilesRoutes.vault, (request, reply) =>
    answer<SecretVaultResponse>(reply, async () => ({ vault: await service.getVault(request.query.workspace, request.query.repoKey) }))
  );

  app.delete<{ Querystring: VaultQuery }>(secretFilesRoutes.vault, (request, reply) =>
    answer(reply, async () => {
      await service.deleteVault(request.query.workspace, request.query.repoKey);
      return reply.code(204).send();
    })
  );

  app.get<{ Querystring: VaultQuery & { path?: unknown } }>(secretFilesRoutes.candidates, (request, reply) =>
    answer<SecretFileCandidatesResponse>(reply, () => service.candidates(request.query))
  );

  app.post(secretFilesRoutes.setup, (request, reply) =>
    answer<SecretVaultResponse>(reply, async () => ({ vault: await service.setup(request.body, actorOf(request.principal ?? USER_PRINCIPAL)) }))
  );

  app.put(secretFilesRoutes.files, (request, reply) =>
    answer<SecretVaultResponse>(reply, async () => ({ vault: await service.updateFiles(request.body, actorOf(request.principal ?? USER_PRINCIPAL)) }))
  );

  app.post(secretFilesRoutes.push, (request, reply) =>
    answer<SecretVaultResponse>(reply, async () => ({ vault: await service.push(request.body, actorOf(request.principal ?? USER_PRINCIPAL)) }))
  );

  app.post(secretFilesRoutes.reset, (request, reply) =>
    answer<SecretVaultResponse>(reply, async () => ({ vault: await service.reset(request.body, actorOf(request.principal ?? USER_PRINCIPAL)) }))
  );

  app.get<{ Querystring: VaultQuery & { projectPath?: unknown; path?: unknown } }>(secretFilesRoutes.compare, (request, reply) =>
    answer<SecretFileCompareResponse>(reply, () => service.compare(request.query))
  );
}
