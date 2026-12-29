/**
 * Grok adapter — what each update must hold to be read
 * (`support/frame-shape.ts`), on the ACP channel and on the private one.
 */

import { recordOrUndefined } from "@orquester/config/json";

import { shapedFrame, type FrameShape } from "../../support/frame-shape.ts";
import type { RequestPermissionRequest } from "./acp/_generated/schema.ts";
import type { XaiAskUserQuestionParams, XaiExitPlanModeParams } from "./acp/_generated/xai.ts";

const CHUNK: FrameShape = { content: { type: "string", text: "text" } };
const TOOL_CALL: FrameShape = { title: "string", kind: "string", status: "string" };

/** By `sessionUpdate`. */
const UPDATE_SHAPES: Readonly<Record<string, FrameShape>> = {
  user_message_chunk: CHUNK,
  agent_message_chunk: CHUNK,
  agent_thought_chunk: CHUNK,
  tool_call: TOOL_CALL,
  tool_call_update: TOOL_CALL,
  plan: { entries: [{ content: "text", status: "string" }] },
  available_commands_update: {
    availableCommands: [{ name: "text", description: "text", input: { hint: "string" } }]
  },
  current_mode_update: { currentModeId: "text" },
  session_info_update: { title: "string" },
  hook_run_started: { event_name: "string", tool_name: "string" },
  hook_execution: {
    event_name: "string",
    tool_name: "string",
    runs: [{ status: { status: "string", error: "string" } }]
  }
};

/** A notification's params as the normaliser may read them; one without an update record has no `update`. */
export function readableNotification(params: unknown): Record<string, unknown> {
  const name = recordOrUndefined(recordOrUndefined(params)?.update)?.sessionUpdate;
  return shapedFrame(params, { update: (typeof name === "string" ? UPDATE_SHAPES[name] : undefined) ?? {} });
}

const PERMISSION: FrameShape = { toolCall: TOOL_CALL, options: [{ optionId: "text", kind: "string" }] };
const QUESTION: FrameShape = {
  questions: [
    {
      id: "string",
      question: "text",
      options: [{ label: "text", description: "string", preview: "string" }],
      multiSelect: "boolean"
    }
  ]
};

/** `session/request_permission`. One that offers no option can only be cancelled. */
export function readablePermission(params: unknown): RequestPermissionRequest {
  const { toolCall = {}, options = [], ...rest } = shapedFrame(params, PERMISSION);
  return { ...rest, toolCall, options } as unknown as RequestPermissionRequest;
}

/** `_x.ai/ask_user_question`. */
export function readableQuestion(params: unknown): XaiAskUserQuestionParams {
  const { questions = [], ...rest } = shapedFrame(params, QUESTION);
  const asked = (questions as { options?: unknown }[]).map(({ options = [], ...question }) => ({ ...question, options }));
  return { ...rest, questions: asked } as unknown as XaiAskUserQuestionParams;
}

/** `_x.ai/exit_plan_mode`. */
export function readableExitPlan(params: unknown): XaiExitPlanModeParams {
  return shapedFrame(params, { planContent: "string" }) as unknown as XaiExitPlanModeParams;
}
