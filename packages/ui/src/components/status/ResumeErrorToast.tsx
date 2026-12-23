import React from "react";
import { AlertTriangle } from "lucide-react";
import { launchWithNotice } from "../../lib/launch-notice";
import { useAppStore } from "../../store/app";
import { Toast, useLingering } from "./Toast";
import { ACTION_TOAST_AUTO_DISMISS_MS, useAutoDismiss } from "./use-auto-dismiss";

/**
 * Toast for a refused resume. The daemon answers `RESUME_UNAVAILABLE` rather
 * than quietly starting a fresh session the user would mistake for their old
 * one — so nothing was launched, and the only useful recovery is offered here:
 * start a fresh session with the same agent, under the same account/model, in
 * the project the refused attempt targeted (`startFreshFromResumeError`).
 *
 * Positioning belongs to {@link ToastStack} — this renders only its card.
 */
export const ResumeErrorToast: React.FC = () => {
  const error = useAppStore((s) => s.resumeError);
  const dismiss = useAppStore((s) => s.dismissResumeError);
  const startFresh = useAppStore((s) => s.startFreshFromResumeError);
  const hold = useAutoDismiss(
    error ? `${error.agentId}\u0000${error.message}` : null,
    dismiss,
    ACTION_TOAST_AUTO_DISMISS_MS
  );

  const { shown, leaving } = useLingering(error);

  if (!shown) {
    return null;
  }

  return (
    <Toast
      icon={<AlertTriangle size={15} className="text-warn" aria-hidden />}
      title={shown.message}
      action={{
        label: "Start fresh",
        title: `Start a fresh ${shown.agentName} session`,
        onClick: () => launchWithNotice(startFresh(), shown.agentName)
      }}
      onDismiss={dismiss}
      leaving={leaving}
      hold={hold}
    />
  );
};
