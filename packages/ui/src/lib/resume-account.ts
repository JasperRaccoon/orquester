import type { AgentConversationSummary } from "@orquester/api";

/**
 * Which account a resume must launch under.
 *
 * - home `account`: only that account sees the transcript, so force it.
 * - home `system`: every managed home symlinks to it, so honour the caller's
 *   choice; with none, omit the id so the daemon applies its per-agent default.
 *   Never pin System: that home may be signed out.
 * - no home (older daemon): the caller's choice.
 */
export function resumeAccountId(
  conversation: AgentConversationSummary,
  fallback?: string
): string | undefined {
  if (conversation.home === "account") {
    return conversation.accountId ?? fallback;
  }
  return fallback;
}
