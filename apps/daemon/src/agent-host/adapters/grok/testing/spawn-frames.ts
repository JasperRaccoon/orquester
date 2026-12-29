/**
 * `session/update` bodies of Grok's `spawn_subagent` calls, for the normaliser's
 * tests: the shape every captured tool call has, filled with what the captures do not
 * reach.
 */

/** `kind` is not captured for this tool; `other` is in the CLI's kind vocabulary and nothing reads it. */
export const SPAWN_META = {
  "x.ai/tool": {
    version: 1,
    name: "spawn_subagent",
    kind: "other",
    namespace: "grok_build",
    label: "Spawn Subagent",
    read_only: false
  }
};

/** Subagent ids are UUIDv7 ("Subagent id must be a UUIDv7", the CLI's own message). */
export const SUB_A = "01a0c1a9-7b2e-7c3d-8e4f-0123456789ab";
export const SUB_B = "01a0c1aa-1111-7222-8333-444455556666";

export function spawnStart(callId: string, input: Record<string, unknown>): Record<string, unknown> {
  return { sessionUpdate: "tool_call", toolCallId: callId, title: "spawn_subagent", rawInput: input, _meta: SPAWN_META };
}

export function spawnEnd(
  callId: string,
  status: "completed" | "failed",
  text: string,
  rawOutput?: Record<string, unknown>
): Record<string, unknown> {
  return {
    sessionUpdate: "tool_call_update",
    toolCallId: callId,
    status,
    content: [{ type: "content", content: { type: "text", text } }],
    ...(rawOutput === undefined ? {} : { rawOutput })
  };
}

/** The foreground completion tag: the child ran to its end (`SubagentCompletedOutput`). */
export function completion(subagentId?: string): Record<string, unknown> {
  return { type: "SubagentCompleted", ...(subagentId === undefined ? {} : { subagent_id: subagentId }) };
}

/**
 * A spawn's text answer: a background launch's, or a foreground one the CLI
 * moved to the background ("Subagent took longer than the foreground budget
 * and was moved to the background…", the binary's own string). T3's tests name
 * the `Text` shape; not captured here.
 */
export function textAnswer(subagentId: string, lead = "Subagent started."): Record<string, unknown> {
  const labels = `subagent_id: ${subagentId}\ntype: general-purpose\ndescription: run tests`;
  return { type: "Text", text: `${lead}\n${labels}` };
}
