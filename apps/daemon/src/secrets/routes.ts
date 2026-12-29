import type { FastifyInstance, FastifyReply, FastifyRequest } from "fastify";
import { join, basename } from "node:path";

import {
  secretsRoutes,
  type SecretResponse,
  type SecretsListResponse
} from "@orquester/api";

import { requestPrincipal } from "../agent-chat/tool-approvals.ts";
import { describeProjectPath } from "../recent-projects.ts";
import { SecretsError, toSecretsError, type SecretsLogger, type SecretsService } from "./service.ts";

export interface SecretsRoutesDeps {
  /** The one shared service: both transports register against the same instance. */
  service: SecretsService;
  /** The workspaces root now (an agent's project is spelled from it). */
  workspacesDir: () => string;
  logger?: SecretsLogger;
}

/**
 * An agent principal's project in the stored spelling (`<workspacesDir>/<workspace>/<project>`),
 * or null when it has none. Its `projectPath` is canonical (realpath'd); the stored form is the
 * raw join, as `ProjectSummary.path` spells it.
 */
export function agentProjectPath(workspacesDir: string, canonical: string): string | null {
  if (canonical === "") return null;
  const described = describeProjectPath(workspacesDir, canonical);
  if (described) return join(workspacesDir, described.workspace, described.name);
  // A canonical path under a symlinked workspaces root: the last two segments name it.
  const name = basename(canonical);
  const workspace = basename(join(canonical, ".."));
  return describeProjectPath(workspacesDir, join(workspacesDir, workspace, name)) ? join(workspacesDir, workspace, name) : null;
}

/**
 * `/api/secrets/*` (paths from `secretsRoutes`). Both transports, behind the
 * same bearer hook as every `/api` route. Every refusal is `{ code, message }` with a
 * `SecretsErrorCode`; a message never quotes a value, and an unexpected error answers a fixed message
 * (its own is only logged, by name).
 *
 * - Reads answer names, scopes and allowed commands to any principal; an agent's list is always its
 *   own project's (and the global ones), whatever it asks for.
 * - Every change of a secret or an allowed command is the owner's (`user`): 403 `OWNER_ONLY` else.
 * - Runs have no route: agent chats start, read and cancel them through `DaemonApi`
 *   (`secretRunStart` and friends, `./wiring.ts`), bound to their own chat.
 */
export function registerSecretsRoutes(app: FastifyInstance, deps: SecretsRoutesDeps): void {
  const { service } = deps;
  const logger = deps.logger ?? console;
  const fail = (reply: FastifyReply, error: unknown): FastifyReply => {
    const mapped = toSecretsError(error);
    if (!(error instanceof SecretsError)) logger.error(`secrets: a request failed (${error instanceof Error ? error.name : typeof error})`);
    return reply.code(mapped.status).send({ code: mapped.code, message: mapped.message });
  };

  app.get<{ Querystring: { projectPath?: unknown } }>(secretsRoutes.list, async (request, reply): Promise<SecretsListResponse | void> => {
    try {
      const principal = requestPrincipal(request);
      if (principal.kind === "agent") return await service.list(agentProjectPath(deps.workspacesDir(), principal.projectPath));
      return await service.list(request.query.projectPath);
    } catch (error) {
      return fail(reply, error);
    }
  });

  app.post(secretsRoutes.list, async (request, reply): Promise<SecretResponse | void> => {
    try {
      const secret = await service.create(request.body, requestPrincipal(request));
      return reply.code(201).send({ secret } satisfies SecretResponse);
    } catch (error) {
      return fail(reply, error);
    }
  });

  app.put<{ Params: { id: string } }>(secretsRoutes.secret, async (request, reply): Promise<SecretResponse | void> => {
    try {
      return { secret: await service.update(request.params.id, request.body, requestPrincipal(request)) };
    } catch (error) {
      return fail(reply, error);
    }
  });

  app.delete<{ Params: { id: string } }>(secretsRoutes.secret, async (request, reply) => {
    try {
      await service.remove(request.params.id, requestPrincipal(request));
      return reply.code(204).send();
    } catch (error) {
      return fail(reply, error);
    }
  });

  app.post<{ Params: { id: string } }>(secretsRoutes.allowed, async (request, reply): Promise<SecretResponse | void> => {
    try {
      return { secret: await service.addAllowed(request.params.id, request.body, requestPrincipal(request)) };
    } catch (error) {
      return fail(reply, error);
    }
  });

  app.put<{ Params: { id: string; entryId: string } }>(secretsRoutes.allowedEntry, async (request, reply): Promise<SecretResponse | void> => {
    try {
      return { secret: await service.updateAllowed(request.params.id, request.params.entryId, request.body, requestPrincipal(request)) };
    } catch (error) {
      return fail(reply, error);
    }
  });

  app.delete<{ Params: { id: string; entryId: string } }>(secretsRoutes.allowedEntry, async (request, reply): Promise<SecretResponse | void> => {
    try {
      return { secret: await service.removeAllowed(request.params.id, request.params.entryId, requestPrincipal(request)) };
    } catch (error) {
      return fail(reply, error);
    }
  });
}
