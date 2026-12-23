import React from "react";
import { KeyRound } from "lucide-react";
import { useAppStore } from "../../store/app";
import { agentAuthNoticeKey, type AgentAuthNotice } from "../../lib/agent-auth-notice";
import { useRegistry } from "../../hooks";
import { Toast, useLingering } from "./Toast";
import { ACTION_TOAST_AUTO_DISMISS_MS, useAutoDismiss } from "./use-auto-dismiss";

/** What the daemon's message adds to the title and the button: it often only repeats both. */
function detailOf(notice: AgentAuthNotice): string | null {
  const said = notice.message.replace(/\s*Open Settings → Accounts\.?\s*$/, "").trim();
  return notice.tone !== "status" && /^\S+ is not signed in\.?$/.test(said) ? null : said || null;
}

/**
 * Toast for a chat provider's `auth.status` reporting an error (spec §7.7).
 *
 * Distinct from the plain `NoticeToast` because it carries an action: the fix
 * is always the same place — Settings → Accounts — and a notice that names a
 * problem without a way to it is a dead end. The thread itself keeps its own
 * banner; this is the ambient copy for a user who is looking elsewhere.
 *
 * Positioning belongs to {@link ToastStack} — this renders only its card.
 */
export const AgentAuthErrorToast: React.FC = () => {
  const error = useAppStore((s) => s.agentAuthError);
  const dismiss = useAppStore((s) => s.dismissAgentAuthError);
  const openSettings = useAppStore((s) => s.openSettings);
  const hold = useAutoDismiss(
    error ? agentAuthNoticeKey(error) : null,
    dismiss,
    ACTION_TOAST_AUTO_DISMISS_MS
  );

  const agents = useRegistry().agents;
  const { shown, leaving } = useLingering(error);

  if (!shown) {
    return null;
  }

  // The alarming title is reserved for a snapshot that can PROVE the credential
  // is the problem (§7.7; T3 `ProviderStatusBanner.tsx:78-81`). An ambiguous
  // `unknown` gets the neutral one — telling a user to re-authenticate an
  // account that is signed in perfectly well is worse than saying nothing.
  const signIn = shown.tone !== "status";
  // The notice carries the adapter's id ("grok"); the user knows the agent by name.
  const name = agents.find((agent) => `provider:${agent.chat?.adapter}` === shown.sessionId)?.name ?? shown.agentName;

  return (
    <Toast
      icon={<KeyRound size={15} className={signIn ? "text-danger" : "text-neutral-400"} aria-hidden />}
      title={signIn ? `${name} needs signing in again` : `${name} status`}
      message={detailOf(shown)}
      action={{
        label: signIn ? "Sign in" : "Open accounts",
        title: "Settings → Accounts",
        onClick: () => {
          dismiss();
          openSettings("accounts");
        }
      }}
      onDismiss={dismiss}
      leaving={leaving}
      hold={hold}
    />
  );
};
