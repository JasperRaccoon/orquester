/**
 * "Load full output" in the embed: the app's own read (`readFullOutput`,
 * `lib/agent-chat/full-output.ts`), with the two reads `AgentChatView`'s
 * viewer makes served by the host's loaders — the item through `item`
 * (`GET …/items/:itemId`, the transport's `readItem`), and the call's
 * streamed output through `itemOutput`, window by window, as the transport
 * reads `GET …/items/:itemId/output` (`readItemOutput`). `null` from
 * `itemOutput` is that route's 404: as in the app, the item answers instead.
 *
 * The viewer is offered only with both loaders (`EmbedChat`): which of the two
 * reads a row ends up needing is known only once the first has answered.
 */

import type { ThreadItemOutputResponse, ThreadItemResponse } from "@orquester/api/agent-chat";

import {
  fullOutputNotes,
  fullOutputText,
  fullOutputViewerCopy,
  readFullOutput,
  type FullOutputSource
} from "../../../../packages/ui/src/lib/agent-chat/full-output";
import { joinItemOutputWindows } from "../../../../packages/ui/src/lib/agent-chat/item-output.logic";

import type { EmbedLoaders } from "./types";

type ItemOutputLoader = NonNullable<EmbedLoaders["itemOutput"]>;

/** The two loaders the viewer reads through. */
export type FullOutputLoaders = Required<Pick<EmbedLoaders, "item" | "itemOutput">>;

/** What the viewer shows once a read settled. */
export type FullOutputResult =
  | { kind: "output"; title: string; text: string; notes: readonly string[] }
  | { kind: "error"; title: string; error: string };

/** `GET …/items/:itemId`'s answer: an item of a kind the viewer can show. */
const isItemResponse = (body: unknown): body is ThreadItemResponse => {
  const item = typeof body === "object" && body !== null ? (body as Record<string, unknown>).item : undefined;
  if (typeof item !== "object" || item === null) return false;
  const kind = (item as Record<string, unknown>).kind;
  return kind === "message" || kind === "activity";
};

/** The call's streamed output through the host's loader; its `null` is an answer only to the first window. */
const readStreamedOutput = (
  loader: ItemOutputLoader,
  sessionId: string,
  itemId: string,
  signal: AbortSignal
): Promise<ThreadItemOutputResponse | null> =>
  joinItemOutputWindows(async (offset, maxBytes) => {
    const body = await loader({ sessionId, itemId, offset, maxBytes }, signal);
    if (body === null && offset > 0) throw new Error("Expected a tool call's streamed output.");
    return body;
  });

/** Read one row's whole output for the viewer, as the app's viewer does; never rejects. */
export async function loadFullOutput(
  loaders: FullOutputLoaders,
  sessionId: string,
  itemId: string,
  source: FullOutputSource | undefined,
  signal: AbortSignal
): Promise<FullOutputResult> {
  const copy = fullOutputViewerCopy(source);
  try {
    const output = await readFullOutput(
      {
        item: async (id) => {
          const body: unknown = await loaders.item({ sessionId, itemId: id }, signal);
          if (!isItemResponse(body)) throw new Error("Expected a thread item.");
          return body;
        },
        streamedOutput: (id) => readStreamedOutput(loaders.itemOutput, sessionId, id, signal)
      },
      itemId,
      source
    );
    return {
      kind: "output",
      title: copy.title,
      text: output.kind === "item" ? fullOutputText(output.item) : output.text,
      notes: fullOutputNotes(output)
    };
  } catch {
    return { kind: "error", title: copy.title, error: copy.missing };
  }
}
