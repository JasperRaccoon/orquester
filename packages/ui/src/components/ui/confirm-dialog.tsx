import React, { useState } from "react";
import { AlertTriangle } from "lucide-react";
import { Button } from "./button";
import { Input } from "./input";
import { Modal } from "./modal";
import { cn } from "../../lib/cn";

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
        <div className="mb-3 flex items-center gap-2.5">
          <span
            className={cn(
              "flex h-8 w-8 shrink-0 items-center justify-center rounded-lg",
              danger ? "bg-danger-500/10 text-danger" : "bg-neutral-800 text-neutral-300"
            )}
          >
            <AlertTriangle size={16} aria-hidden />
          </span>
          <p className="min-w-0 text-sm font-medium text-neutral-100 [overflow-wrap:anywhere]">{title}</p>
        </div>

        <div className="text-sm leading-relaxed text-neutral-400 [overflow-wrap:anywhere]">{message}</div>

        {confirmText && (
          <Input
            autoFocus
            aria-label={`Type ${confirmText} to confirm`}
            autoComplete="off"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            className="mt-3"
            placeholder={confirmText}
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                confirm();
              }
            }}
          />
        )}

        {/* On a phone the two stack full-width, the action on top and in
            thumb reach; side by side from `sm` up. */}
        <div className="mt-4 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <Button
            variant="outline"
            size="sm"
            className="w-full sm:w-auto"
            // A destructive prompt starts on the safe choice; Tab reaches the action.
            autoFocus={!confirmText && danger}
            onClick={onCancel}
          >
            Cancel
          </Button>
          <Button
            size="sm"
            disabled={!gateOk}
            autoFocus={!confirmText && !danger}
            onClick={confirm}
            className={cn(
              "w-full sm:w-auto",
              danger && "bg-danger-600 text-white hover:bg-danger-500",
              danger && "disabled:bg-danger-600/40 disabled:text-white/70"
            )}
          >
            {confirmLabel}
          </Button>
        </div>
      </div>
    </Modal>
  );
};
