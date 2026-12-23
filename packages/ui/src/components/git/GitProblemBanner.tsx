import React, { useId, useState } from "react";
import { AlertCircle, ChevronDown, X } from "lucide-react";
import { cn } from "../../lib/cn";
import { Button, IconButton } from "../ui";
import { gitProblem, type SyncOp } from "./sync";

const NEXT_LABEL: Record<SyncOp, string> = { fetch: "Fetch", pull: "Pull", push: "Push" };

/**
 * A git action that failed: what it means and the step that fixes it. Git's
 * own words are one step away, whole and selectable.
 */
export const GitProblemBanner: React.FC<{
  message: string;
  busy: boolean;
  onSync: (op: SyncOp) => void;
  onDismiss: () => void;
}> = ({ message, busy, onSync, onDismiss }) => {
  const [open, setOpen] = useState(false);
  const outputId = useId();
  const { title, hint, next } = gitProblem(message);
  // A one-line failure already says all git said.
  const more = message.trim().replace(/^(fatal|error):\s*/i, "") !== title;
  return (
    <div
      role="alert"
      className="mx-2 mb-2 shrink-0 animate-rise rounded-lg bg-danger-soft/40 text-ui motion-reduce:animate-none"
    >
      <div className="flex items-start gap-2.5 py-2 pl-3 pr-1.5">
        <AlertCircle size={15} className="mt-0.5 shrink-0 text-danger" aria-hidden />
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-4 gap-y-2">
          <div className="min-w-0 flex-1 basis-52">
            <p className="font-medium text-neutral-50 [overflow-wrap:anywhere]">{title}</p>
            {hint && <p className="text-pretty text-xs text-neutral-300">{hint}</p>}
          </div>
          <div className="flex shrink-0 items-center gap-1">
            {more && (
              <Button
                size="sm"
                variant="ghost"
                aria-expanded={open}
                aria-controls={outputId}
                onClick={() => setOpen((v) => !v)}
                className="can-hover:hover:bg-danger-500/15"
              >
                Git's output
                <ChevronDown
                  size={13}
                  aria-hidden
                  className={cn("transition-transform duration-200 ease-out-expo motion-reduce:transition-none", open && "rotate-180")}
                />
              </Button>
            )}
            {next && (
              <Button size="sm" variant="secondary" disabled={busy} onClick={() => onSync(next)}>
                {NEXT_LABEL[next]}
              </Button>
            )}
          </div>
        </div>
        <IconButton
          label="Dismiss error"
          title="Dismiss"
          onClick={onDismiss}
          className="text-neutral-300 coarse:-my-1 can-hover:enabled:hover:bg-danger-500/15"
        >
          <X size={14} />
        </IconButton>
      </div>
      {open && (
        <pre
          id={outputId}
          className="max-h-40 animate-fade-in select-text overflow-y-auto overscroll-contain whitespace-pre-wrap px-3 pb-2.5 pl-[2.3125rem] font-mono text-xs text-neutral-300 [overflow-wrap:anywhere] motion-reduce:animate-none short:max-h-24"
        >
          {message.trim()}
        </pre>
      )}
    </div>
  );
};
