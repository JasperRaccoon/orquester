/**
 * What the chat route files share: the path patterns, and the error envelope every chat route
 * answers, whose status is the code's own (`statusForCode`).
 */

import type { FastifyReply } from "fastify";
import { AGENT_CHAT_ERROR_CODES, type AgentChatErrorCode, type AgentChatErrorEnvelope } from "@orquester/api/agent-chat";

import { statusForCode } from "../agent-host/orchestration/errors.ts";

/**
 * Build a Fastify path pattern from the shared route builders, so the daemon
 * and the client can never drift on a path. The builders percent-encode their
 * arguments (correct for a real id), which turns `:id` into `%3Aid` — decode it
 * back so Fastify sees a parameter.
 */
export function pattern(path: string): string {
  return decodeURIComponent(path);
}

export function chatError(code: AgentChatErrorCode, message: string): AgentChatErrorEnvelope {
  return { error: { code, message } };
}

export function refuseChat(reply: FastifyReply, code: AgentChatErrorCode, message: string): FastifyReply {
  return reply.code(statusForCode(code)).send(chatError(code, message));
}

/**
 * Map a `ChatSessionError`/host envelope code onto the closed list. A
 * daemon-side refusal that names no code is a 409 `COMMAND_REJECTED`, the same
 * shape the client's command-rejection banner already understands.
 */
export function chatErrorCode(error: unknown): AgentChatErrorCode {
  const code = (error as { code?: unknown } | null | undefined)?.code;
  return typeof code === "string" && (AGENT_CHAT_ERROR_CODES as readonly string[]).includes(code)
    ? (code as AgentChatErrorCode)
    : "COMMAND_REJECTED";
}
