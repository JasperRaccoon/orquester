import React, { useState } from "react";
import { AlertTriangle } from "lucide-react";
import { Button } from "./button";
import { Input } from "./input";
import { Modal } from "./modal";

export interface ConfirmDialogProps {
  open: boolean;
  title: string;
  /** Body message (string or rich node). */
  message: React.ReactNode;
  confirmLabel?: string;
  /** When set, the confirm button is disabled until the user types this exactly. */
  confirmText?: string;
  /** Styles the confirm button + header icon as destructive (default true). */
  danger?: boolean;
  /** Disables the confirm button (e.g. while what the message lists is still loading). */
  confirmDisabled?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}

/**
 * Confirmation dialog built on Modal (no confirm primitive exists). Optional
 * `confirmText` adds a typed-name gate for irreversible actions (e.g. deleting
 * a workspace, which rm -rf's all its projects). Layout mirrors AuthModal.
 */
export const ConfirmDialog: React.FC<ConfirmDialogProps> = ({
  open,
  title,
  message,
  confirmLabel = "Delete",
  confirmText,
  danger = true,
  confirmDisabled = false,
  onConfirm,
  onCancel
}) => {
  const [typed, setTyped] = useState("");

  // Reset the typed gate whenever the dialog (re)opens.
  React.useEffect(() => {
    if (open) {
      setTyped("");
    }
  }, [open]);

  const gateOk = (!confirmText || typed === confirmText) && !confirmDisabled;

  const confirm = () => {
    if (gateOk) {
      onConfirm();
    }
  };

  return (
    <Modal open={open} onClose={onCancel} className="max-w-sm" ariaLabel={title}>
      <div className="w-full overflow-y-auto p-5">
        <div className="mb-1.5 flex items-start gap-2">
          {/* Only for what cannot be undone: a plain question is not an alarm. */}
          {danger && <AlertTriangle size={16} aria-hidden className="mt-1 shrink-0 text-danger" />}
          <p className="min-w-0 text-read font-semibold text-neutral-100 [overflow-wrap:anywhere]">{title}</p>
        </div>

        <div className="text-sm text-neutral-400 [overflow-wrap:anywhere]">{message}</div>

        {confirmText && (
          <div className="mt-4 space-y-1.5">
            <p aria-hidden className="text-xs text-neutral-400 [overflow-wrap:anywhere]">
              Type <span className="font-medium text-neutral-100">{confirmText}</span> to confirm
            </p>
            <Input
              autoFocus
              aria-label={`Type ${confirmText} to confirm`}
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  confirm();
                }
              }}
            />
          </div>
        )}

        {/* On a phone the two stack full-width, the action on top and in
            thumb reach; side by side from `sm` up. */}
        <div className="mt-5 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <Button
            variant="secondary"
            className="w-full sm:w-auto"
            // A destructive prompt starts on the safe choice; Tab reaches the action.
            autoFocus={!confirmText && danger}
            onClick={onCancel}
          >
            Cancel
          </Button>
          <Button
            variant={danger ? "danger" : "default"}
            disabled={!gateOk}
            autoFocus={!confirmText && !danger}
            onClick={confirm}
            className="w-full sm:w-auto"
          >
            {confirmLabel}
          </Button>
        </div>
      </div>
    </Modal>
  );
};
