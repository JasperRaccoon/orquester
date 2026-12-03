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
 * - `GET graphs/:id/export` — the graph as one graph file (`application/zip`, an attachment), and
 *   `POST graphs/import` — a NEW graph from one, 201 `ImportKnowledgeGraphResponse` (spec
 *   docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md). The USER's only. The
 *   upload is the raw `application/octet-stream` body (never base64 in JSON), streamed to a scratch
 *   file capped at `MAX_UPLOAD_BYTES` and removed before the answer; a refusal that leaves the body
 *   unread closes the connection.
 */

import { open, type FileHandle } from "node:fs/promises";
import type { FastifyInstance, FastifyReply, FastifyRequest } from "fastify";
import { z } from "zod";
import {
  MAX_UPLOAD_BYTES,
  knowledgeRoutes,
  type CreateKnowledgeGraphRequest,
  type ImportKnowledgeGraphResponse,
  type KnowledgeGraphView,
  type KnowledgeGraphsResponse,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";
import type { CallerPrincipal } from "@orquester/api/agent-chat";

import { contentDisposition } from "../download.ts";
import { declaredLengthExceedsCap, discardUpload, isUploadTooLarge, receiveUpload } from "../upload-stream.ts";
import type { KnowledgeSettingsPort } from "./ports.ts";
import { KnowledgeError, type KnowledgeLogger, knowledgeFrameworkError } from "./store/errors.ts";

export interface KnowledgeGraphRoutesDeps {
  settings: Pick<KnowledgeSettingsPort, "enabled">;
  /** The graphs the caller knows (`sessionId` absent: the user, every graph). */
  list(sessionId: string | undefined): Promise<KnowledgeGraphsResponse>;
  create(request: CreateKnowledgeGraphRequest): Promise<KnowledgeGraphView>;
  update(graphId: string, request: UpdateKnowledgeGraphRequest): Promise<KnowledgeGraphView>;
  remove(graphId: string): Promise<void>;
  /** The graph's file, written to `path`; `discard` removes it once it was sent (or could not be). */
  exportGraph(graphId: string): Promise<{ fileName: string; path: string; bytes: number; discard(): Promise<void> }>;
  /** A scratch path the upload is streamed to (its directory exists). */
  uploadPath(): Promise<string>;
  /** A new graph from the graph file at `file`. */
  importGraph(file: string): Promise<ImportKnowledgeGraphResponse>;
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

  app.get<{ Params: { id: string } }>(
    `${graphPath}/export`,
    handle(async (request, reply) => {
      userOnly(request);
      const file = await deps.exportGraph((request.params as { id: string }).id);
      let handle: FileHandle;
      try {
        handle = await open(file.path, "r");
      } finally {
        // Once it is open the scratch file is unlinked: its bytes are read from the open handle, and
        // nothing is left on disk whether the download finishes, is abandoned, or the daemon stops.
        await file.discard();
      }
      const stream = handle.createReadStream();
      // Where an open file cannot be unlinked, it goes when the stream closes (sent or abandoned).
      stream.once("close", () => void file.discard());
      return reply
        .code(200)
        .header("content-type", "application/zip")
        .header("content-disposition", contentDisposition(file.fileName))
        .header("content-length", String(file.bytes))
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .send(stream);
    })
  );

  // The upload, in its own scope: only here is a body handed over as the raw stream, whatever its
  // media type, so the route itself answers the one it does not take (never a JSON parser's error).
  app.register(async (upload) => {
    upload.removeAllContentTypeParsers();
    upload.addContentTypeParser("*", (_request, payload, done) => done(null, payload));
    upload.setErrorHandler((error, _request, reply) => fail(reply, knowledgeFrameworkError(error) ?? error));

    const tooLarge = (): KnowledgeError => new KnowledgeError("KNOWLEDGE_TOO_LARGE", `The file is larger than ${Math.floor(MAX_UPLOAD_BYTES / (1024 * 1024))} MB.`);
    /** A refusal before the body was read: the connection closes, so the rest of the upload is not sent. */
    const refuseUnread = (reply: FastifyReply, error: unknown): FastifyReply => fail(reply.header("connection", "close"), error);

    upload.post(knowledgeRoutes.graphImport, async (request, reply) => {
      let path: string;
      try {
        if (!deps.settings.enabled()) {
          throw new KnowledgeError("KNOWLEDGE_DISABLED", "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.");
        }
        userOnly(request);
        if ((request.headers["content-type"] ?? "").split(";")[0]!.trim().toLowerCase() !== "application/octet-stream") {
          throw new KnowledgeError("KNOWLEDGE_INVALID", "Send the graph file as an application/octet-stream body.", 415);
        }
        if (declaredLengthExceedsCap(request.headers)) throw tooLarge();
        path = await deps.uploadPath();
      } catch (error) {
        return refuseUnread(reply, error);
      }
      try {
        await receiveUpload(request.raw, path, 0o600);
      } catch (error) {
        // `receiveUpload` removed the partial file; the body may be partly unread.
        return refuseUnread(reply, isUploadTooLarge(error) ? tooLarge() : error);
      }
      try {
        const result = await deps.importGraph(path);
        return await reply.code(201).send(result);
      } catch (error) {
        return fail(reply, error);
      } finally {
        await discardUpload(path);
      }
    });
  });
}
