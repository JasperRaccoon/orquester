import React from "react";
import { Info } from "lucide-react";
import { useAppStore } from "../../store/app";
import { Toast, useLingering } from "./Toast";
import { useAutoDismiss } from "./use-auto-dismiss";

/**
 * Toast for a plain after-the-fact notice with no action of its own — today the
 * "project created, but its setup command didn't start" case, whose modal has
 * already closed onto the created project.
 *
 * Positioning belongs to {@link ToastStack} — this renders only its card.
 */
export const NoticeToast: React.FC = () => {
  const notice = useAppStore((s) => s.notice);
  const dismiss = useAppStore((s) => s.dismissNotice);
  // Advisory and actionless, so it leaves on its own rather than covering the
  // timeline until someone clicks it.
  const hold = useAutoDismiss(notice ? `${notice.title ?? ""}\u0000${notice.message}` : null, dismiss);

  const { shown, leaving } = useLingering(notice);

  if (!shown) {
    return null;
  }

  return (
    <Toast
      icon={<Info size={15} className="text-neutral-400" aria-hidden />}
      title={shown.title || shown.message}
      message={shown.title ? shown.message : null}
      onDismiss={dismiss}
      leaving={leaving}
      hold={hold}
    />
  );
};
