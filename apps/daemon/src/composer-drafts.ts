/** Each chat's unsent composer draft, shared by every client (`packages/api/src/composer-drafts.ts` has the protocol). */

import { EventEmitter } from "node:events";
import type { FastifyInstance } from "fastify";
import {
  COMPOSER_DRAFT_CHANGED,
  COMPOSER_DRAFT_CONFLICT,
  COMPOSER_DRAFT_ITEMS_MAX,
  COMPOSER_DRAFT_TEXT_MAX,
  COMPOSER_DRAFTS_CHANNEL,
  composerDraftRoutes,
  type ComposerDraftConflict,
  type ComposerDraftRecord,
  type ComposerDraftsResponse
} from "@orquester/api";
import { parseComposerDraftsFile, type ComposerDraftsFile, type StoredComposerDraft } from "@orquester/config";
import { z } from "zod";
import type { Broadcaster } from "./broadcaster.ts";
import { TolerantJsonStore } from "./tolerant-json-store.ts";

/** Past this many drafts the oldest go, the cleared ones first. */
const DRAFTS_MAX = 500;

const putSchema = z.object({
  base: z.number().int().nonnegative(),
  clientId: z.string().max(100),
  text: z.string().max(COMPOSER_DRAFT_TEXT_MAX),
  attachments: z.array(z.object({ type: z.enum(["image", "file", "unknown"]), id: z.string().min(1), name: z.string() }).passthrough()).max(COMPOSER_DRAFT_ITEMS_MAX),
  quotes: z.array(z.object({ id: z.string().min(1), text: z.string() })).max(COMPOSER_DRAFT_ITEMS_MAX)
});
type PutDraft = z.infer<typeof putSchema>;

const isEmpty = (draft: Pick<StoredComposerDraft, "text" | "attachments" | "quotes">): boolean =>
  draft.text === "" && draft.attachments.length === 0 && draft.quotes.length === 0;

const contentOf = ({ text, attachments, quotes }: Pick<StoredComposerDraft, "text" | "attachments" | "quotes">): string =>
  JSON.stringify([text, attachments, quotes]);

export class ComposerDraftsService extends TolerantJsonStore {
  private readonly drafts = new Map<string, StoredComposerDraft>();
  private kept: Pick<ComposerDraftsFile, "rejected" | "extra"> = { rejected: [], extra: {} };
  /** The highest revision given out: a draft deleted and written again never repeats one. */
  private revision = 0;
  /** Emits "changed" with the draft as it is now. */
  readonly lifecycle = new EventEmitter();

  constructor(file: string, logger: Pick<Console, "warn" | "error"> = console) {
    super(file, logger, "composer drafts");
  }

  /** Read the file. Never throws; one that cannot be read leaves the drafts in memory only for this run. */
  load(): Promise<void> {
    return this.read(
      (value) => {
        const { drafts, rejected, extra } = parseComposerDraftsFile(value);
        for (const draft of drafts) {
          this.drafts.set(draft.sessionId, draft);
          this.revision = Math.max(this.revision, draft.revision);
        }
        this.kept = { rejected, extra };
      },
      () => {
        this.drafts.clear();
        this.kept = { rejected: [], extra: {} };
      }
    );
  }

  list(): ComposerDraftRecord[] {
    return [...this.drafts.values()] as unknown as ComposerDraftRecord[];
  }

  get(sessionId: string): ComposerDraftRecord {
    const draft: unknown = this.drafts.get(sessionId) ?? { sessionId, revision: 0, text: "", attachments: [], quotes: [], updatedAt: new Date(0).toISOString(), clientId: "" };
    return draft as ComposerDraftRecord;
  }

  /** Writes over revision `base`, and answers the draft; null when the daemon's is another one by now. */
  put(sessionId: string, { base, clientId, text, attachments, quotes }: PutDraft): ComposerDraftRecord | null {
    const current = this.get(sessionId);
    // A repeated write (its answer was lost) finds itself.
    if (contentOf(current) === contentOf({ text, attachments, quotes })) return current;
    if (base !== current.revision) return null;
    this.revision = Math.max(Date.now(), this.revision + 1);
    // Deleted first: the map keeps the order of the last writes.
    this.drafts.delete(sessionId);
    this.drafts.set(sessionId, { sessionId, revision: this.revision, text, attachments, quotes, updatedAt: new Date().toISOString(), clientId });
    if (this.drafts.size > DRAFTS_MAX) {
      const oldest = [...this.drafts.values()].find(isEmpty)?.sessionId ?? this.drafts.keys().next().value;
      if (oldest !== undefined) this.drafts.delete(oldest);
    }
    this.save();
    const draft = this.get(sessionId);
    this.lifecycle.emit("changed", draft);
    return draft;
  }

  /** A closed chat's draft goes with it. */
  delete(sessionId: string): void {
    if (this.drafts.delete(sessionId)) this.save();
  }

  private save(): void {
    void this.queueWrite(() => ({ version: 1, drafts: [...this.drafts.values(), ...this.kept.rejected], ...this.kept.extra }));
  }
}

export function publishComposerDraftEvents(service: ComposerDraftsService, broadcaster: Pick<Broadcaster, "publish">): void {
  service.lifecycle.on("changed", (draft: ComposerDraftRecord) => broadcaster.publish(COMPOSER_DRAFTS_CHANNEL, COMPOSER_DRAFT_CHANGED, draft));
}

/** On both transports, like /api/todos. */
export function registerComposerDraftRoutes(
  app: FastifyInstance,
  deps: { service: ComposerDraftsService; isChatSession(id: string): boolean }
): void {
  app.get(composerDraftRoutes.list, async (): Promise<ComposerDraftsResponse> => ({ drafts: deps.service.list() }));

  app.put<{ Params: { sessionId: string }; Body: unknown }>("/api/composer-drafts/:sessionId", async (request, reply) => {
    const { sessionId } = request.params;
    if (!deps.isChatSession(sessionId)) {
      return reply.code(404).send({ code: "THREAD_NOT_FOUND", message: "No chat session with that id." });
    }
    const body = putSchema.safeParse(request.body);
    if (!body.success) {
      return reply.code(400).send({ code: "INVALID_REQUEST", message: "Not a composer draft, or too long to share between devices." });
    }
    const draft = deps.service.put(sessionId, body.data);
    if (draft) return draft;
    const conflict: ComposerDraftConflict = {
      code: COMPOSER_DRAFT_CONFLICT,
      message: "Another device changed this draft.",
      current: deps.service.get(sessionId)
    };
    return reply.code(409).send(conflict);
  });
}
