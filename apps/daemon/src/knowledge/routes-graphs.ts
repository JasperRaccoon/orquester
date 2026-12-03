/**
 * Knowledge Graph plugin — the graph routes (paths from `knowledgeRoutes`, `@orquester/api`
 * `knowledge.ts`; spec docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md,
 * "Routes and events"). Both transports, behind the same bearer hook as every `/api` route. Every
 * refusal is `{ code, message }` with a `KnowledgeErrorCode`; every route refuses with 409
 * `KNOWLEDGE_DISABLED` while the plugin is off.
 *
 * - `GET graphs` — `KnowledgeGraphsResponse`: every graph for the user; for a chat (an in-chat
 *   agent's server-stamped principal, else `?sessionId=`), only the graphs it knows.
 * - `POST graphs` `CreateKnowledgeGraphRequest`, `PATCH graphs/:id` `UpdateKnowledgeGraphRequest`,
 *   `DELETE graphs/:id` — the USER's only: an in-chat agent is refused (agents do not create,
 *   rename or delete graphs; the user does that in the Knowledge tab).
 */

import type { FastifyInstance, FastifyReply, FastifyRequest } from "fastify";
import { z } from "zod";
import {
  knowledgeRoutes,
  type CreateKnowledgeGraphRequest,
  type KnowledgeGraphView,
  type KnowledgeGraphsResponse,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";
import type { CallerPrincipal } from "@orquester/api/agent-chat";

import type { KnowledgeSettingsPort } from "./ports.ts";
import { KnowledgeError, type KnowledgeLogger, knowledgeFrameworkError } from "./store/errors.ts";

export interface KnowledgeGraphRoutesDeps {
  settings: Pick<KnowledgeSettingsPort, "enabled">;
  /** The graphs the caller knows (`sessionId` absent: the user, every graph). */
  list(sessionId: string | undefined): Promise<KnowledgeGraphsResponse>;
  create(request: CreateKnowledgeGraphRequest): Promise<KnowledgeGraphView>;
  update(graphId: string, request: UpdateKnowledgeGraphRequest): Promise<KnowledgeGraphView>;
  remove(graphId: string): Promise<void>;
  logger?: KnowledgeLogger;
}

/** The service checks limits and meaning (name length and uniqueness, the caps). */
const createSchema = z.object({
  name: z.string(),
  description: z.string().optional(),
  subject: z.string().optional(),
  globalChats: z.boolean().optional()
});
const updateSchema = z.object({
  name: z.string().optional(),
  description: z.string().optional(),
  subject: z.string().optional(),
  globalChats: z.boolean().optional()
});
const listQuerySchema = z.object({ sessionId: z.string().min(1).max(200).optional() });

function parse<T extends z.ZodTypeAny>(schema: T, value: unknown, what: string): z.output<T> {
  const parsed = schema.safeParse(value ?? {});
  if (parsed.success) return parsed.data;
  const issue = parsed.error.issues[0];
  const where = issue && issue.path.length > 0 ? `${issue.path.join(".")}: ` : "";
  throw new KnowledgeError("KNOWLEDGE_INVALID", `Invalid ${what} — ${where}${issue?.message ?? "invalid"}.`);
}

export function registerKnowledgeGraphRoutes(app: FastifyInstance, deps: KnowledgeGraphRoutesDeps): void {
  app.register(async (scope) => registerGraphRoutes(scope, deps));
}

function registerGraphRoutes(app: FastifyInstance, deps: KnowledgeGraphRoutesDeps): void {
  const logger = deps.logger ?? console;

  const fail = (reply: FastifyReply, error: unknown): FastifyReply => {
    if (error instanceof KnowledgeError) return reply.code(error.status).send({ code: error.code, message: error.message });
    logger.error(`knowledge: a graph request failed (${error instanceof Error ? error.message : String(error)})`);
    return reply.code(500).send({ code: "KNOWLEDGE_ERROR", message: "The knowledge request failed." });
  };

  app.setErrorHandler((error, _request, reply) => fail(reply, knowledgeFrameworkError(error) ?? error));

  const agentOf = (request: FastifyRequest): string | undefined => {
    const principal = (request as unknown as { principal?: CallerPrincipal }).principal;
    return principal?.kind === "agent" ? principal.threadId : undefined;
  };

  const handle =
    <T>(run: (request: FastifyRequest, reply: FastifyReply) => Promise<T>) =>
    async (request: FastifyRequest, reply: FastifyReply): Promise<T | FastifyReply> => {
      try {
        if (!deps.settings.enabled()) {
          throw new KnowledgeError("KNOWLEDGE_DISABLED", "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.");
        }
        return await run(request, reply);
      } catch (error) {
        return fail(reply, error);
      }
    };

  /** Graphs are the user's to create, change and delete: an in-chat agent is refused. */
  const userOnly = (request: FastifyRequest): void => {
    if (agentOf(request) !== undefined) {
      throw new KnowledgeError("KNOWLEDGE_INVALID", "Knowledge graphs are created, changed and deleted by the user in the Knowledge tab.", 403);
    }
  };

  app.get(
    knowledgeRoutes.graphs,
    handle(async (request): Promise<KnowledgeGraphsResponse> => {
      const query = parse(listQuerySchema, request.query, "query");
      return deps.list(agentOf(request) ?? query.sessionId);
    })
  );

  app.post(
    knowledgeRoutes.graphs,
    handle(async (request, reply) => {
      userOnly(request);
      const body = parse(createSchema, request.body, "graph");
      return reply.code(201).send(await deps.create(body));
    })
  );

  const graphPath = `${knowledgeRoutes.graphs}/:id`;

  app.patch<{ Params: { id: string } }>(
    graphPath,
    handle(async (request): Promise<KnowledgeGraphView> => {
      userOnly(request);
      const body = parse(updateSchema, request.body, "graph");
      return deps.update((request.params as { id: string }).id, body);
    })
  );

  app.delete<{ Params: { id: string } }>(
    graphPath,
    handle(async (request, reply) => {
      userOnly(request);
      await deps.remove((request.params as { id: string }).id);
      return reply.code(204).send();
    })
  );
}
