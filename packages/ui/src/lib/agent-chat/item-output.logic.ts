/**
 * Agent chat — a tool call's streamed output (`GET …/items/:itemId/output`),
 * joined from the windows the host serves it in. The transport and the embed
 * each pass how they fetch one window.
 *
 * No React import.
 */

import {
  isThreadItemOutputWindow,
  THREAD_ITEM_OUTPUT_MAX_BYTES,
  THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES,
  type ThreadItemOutputResponse,
  type ThreadItemOutputWindowResponse
} from "@orquester/api/agent-chat";

/**
 * The whole join ({@link ThreadItemOutputResponse}), as a host from before
 * windows answers `GET …/items/:itemId/output` whatever the query asks: its
 * route matches on the path alone.
 */
function isWholeItemOutput(body: unknown): body is ThreadItemOutputResponse {
  if (typeof body !== "object" || body === null) return false;
  const record = body as Record<string, unknown>;
  return (
    typeof record.toolUseId === "string" &&
    typeof record.output === "string" &&
    typeof record.complete === "boolean" &&
    typeof record.truncated === "boolean"
  );
}

const utf8 = new TextEncoder();

/**
 * Where the window after `window` starts — `undefined` once `window` reached
 * the join's end — for a window the chain can take: the one asked for (at
 * `offset`, which is 0 or the last window's `nextOffset`: a character
 * boundary of a join that only grows at its end, so the host has no reason
 * to move it), of the same call, within the host's caps, inside the join,
 * and naming as its `nextOffset` exactly where its text ends — never where
 * it began, so every read advances. Anything else throws: windows that do
 * not meet end to end would stitch a text the call never printed.
 */
function nextWindowOffset(
  window: ThreadItemOutputWindowResponse,
  offset: number,
  call: string | null
): number | undefined {
  const bytes = utf8.encode(window.text).length;
  const end = window.offset + bytes;
  const sane =
    window.offset === offset &&
    (call === null || window.toolUseId === call) &&
    window.totalBytes <= THREAD_ITEM_OUTPUT_MAX_BYTES &&
    bytes <= THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES &&
    end <= window.totalBytes &&
    (window.nextOffset === undefined
      ? end === window.totalBytes
      : bytes > 0 && window.nextOffset === end);
  if (!sane) {
    throw new Error("Expected the next window of a tool call's streamed output.");
  }
  return window.nextOffset;
}

/**
 * The call's whole streamed output, joined from the windows `readWindow`
 * answers, or `null` as soon as it answers `null` (the route has none).
 */
export async function joinItemOutputWindows(
  readWindow: (offset: number, maxBytes: number) => Promise<unknown>
): Promise<ThreadItemOutputResponse | null> {
  const texts: string[] = [];
  let offset = 0;
  let call: string | null = null;
  for (;;) {
    const body = await readWindow(offset, THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES);
    if (body === null) return null;
    if (!isThreadItemOutputWindow(body)) {
      if (isWholeItemOutput(body)) return body;
      throw new Error("Expected a tool call's streamed output.");
    }
    const next = nextWindowOffset(body, offset, call);
    call = body.toolUseId;
    texts.push(body.text);
    if (next === undefined) {
      return {
        toolUseId: body.toolUseId,
        output: texts.join(""),
        complete: body.complete,
        truncated: body.truncated
      };
    }
    offset = next;
  }
}
