/**
 * Codex adapter — what each notification must hold to be read
 * (`support/frame-shape.ts`). The generated bindings are types only: nothing
 * checks a frame of another server version against them.
 */

import { shapedFrame, type FrameShape } from "../../support/frame-shape.ts";

const TURN_AND_ITEM = { turnId: "string", itemId: "string" } as const satisfies FrameShape;
const DELTA: FrameShape = { ...TURN_AND_ITEM, delta: "text" };
const WINDOW: FrameShape = { usedPercent: "number", windowDurationMins: "number?", resetsAt: "number?" };
const COUNTS: FrameShape = {
  totalTokens: "count",
  inputTokens: "count",
  cachedInputTokens: "count",
  cacheWriteInputTokens: "count",
  outputTokens: "count",
  reasoningOutputTokens: "count"
};

/** Every item type at once: a name means the same in each type that has it. */
const ITEM: FrameShape = {
  id: "text",
  type: "string",
  status: "string",
  phase: "string?",
  name: "string",
  namespace: "string?",
  text: "text",
  content: [{ type: "string", text: "text" }],
  questions: [{ title: "text", options: ["string"] }],
  command: "string",
  aggregatedOutput: "string?",
  changes: [{ path: "string" }],
  server: "text",
  tool: "string",
  mcpAppResourceUri: "string",
  prompt: "string?",
  receiverThreadIds: ["string"],
  agentThreadId: "text",
  agentPath: "text",
  query: "string",
  path: "string",
  revisedPrompt: "string?"
};
const ITEM_FRAME: FrameShape = { threadId: "text", turnId: "string", item: ITEM };
const HOOK_FRAME: FrameShape = {
  turnId: "string?",
  run: {
    id: "text",
    eventName: "text",
    handlerType: "text",
    sourcePath: "text",
    statusMessage: "string?",
    entries: [{ kind: "string", text: "text" }]
  }
};

const FRAME_SHAPES: Readonly<Record<string, FrameShape>> = {
  "thread/started": { thread: { id: "text" } },
  "thread/status/changed": { status: { type: "string" } },
  "thread/name/updated": { threadName: "string" },
  "thread/tokenUsage/updated": {
    turnId: "text",
    tokenUsage: { total: COUNTS, last: COUNTS, modelContextWindow: "number?" }
  },
  "thread/goal/updated": { turnId: "string" },
  "turn/started": { turn: { id: "text" } },
  "turn/completed": { turn: { id: "text", status: "string", error: { message: "string" } } },
  "turn/diff/updated": { turnId: "string", diff: "text" },
  "turn/plan/updated": { turnId: "string", explanation: "string?", plan: [{ step: "text", status: "string" }] },
  "item/started": ITEM_FRAME,
  "item/completed": ITEM_FRAME,
  "item/fileChange/patchUpdated": TURN_AND_ITEM,
  "item/mcpToolCall/progress": { ...TURN_AND_ITEM, message: "string" },
  "item/agentMessage/delta": DELTA,
  "item/reasoning/textDelta": DELTA,
  "item/reasoning/summaryTextDelta": DELTA,
  "item/commandExecution/outputDelta": DELTA,
  "item/fileChange/outputDelta": DELTA,
  "item/plan/delta": DELTA,
  "hook/started": HOOK_FRAME,
  "hook/completed": HOOK_FRAME,
  error: { turnId: "text", error: { message: "text" } },
  warning: { message: "text" },
  guardianWarning: { message: "text" },
  configWarning: { summary: "text" },
  deprecationNotice: { summary: "text" },
  "account/rateLimits/updated": {
    rateLimits: { limitId: "string?", limitName: "string?", primary: WINDOW, secondary: WINDOW }
  },
  "account/login/completed": { error: "string?" },
  "model/rerouted": { turnId: "string", fromModel: "text", toModel: "text", reason: "text" }
};

/** One item as `thread/turns/list` carries it. */
export function readableItem(item: object): unknown {
  return shapedFrame(item, ITEM);
}

/** A notification's params as the normaliser may read them; `{}` when the frame carried none. */
export function readableParams(method: string, params: unknown): unknown {
  return shapedFrame(params, FRAME_SHAPES[method] ?? {});
}

/** What a request's card is made of; each field has one meaning in every request that has it. */
const REQUEST: FrameShape = {
  threadId: "string",
  turnId: "string",
  itemId: "string",
  command: "string",
  reason: "string",
  message: "string",
  permissions: {},
  previousAccountId: "string",
  isBlocking: "boolean",
  questions: [
    {
      id: "text",
      header: "text",
      question: "text",
      options: [{ label: "text", description: "text" }],
      isOther: "boolean",
      isSecret: "boolean"
    }
  ]
};

/** A server request's params as the session may read them. */
export function readableRequest(params: unknown): Record<string, unknown> {
  return shapedFrame(params, REQUEST);
}
