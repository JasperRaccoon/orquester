import React from "react";

import { cn } from "../../lib/cn";
import { CopyButton } from "../agent-chat/primitives/CopyButton";
import { ActivityPulse } from "../ui/activity-pulse";

export interface ScreenStateProps {
  /** Something is on its way (starting, connecting): the moving bars instead of an icon. */
  working?: boolean;
  /** What the screen is, when nothing is moving. */
  icon?: React.ReactNode;
  title: string;
  /** What is happening, or why, and what happens next: one or two sentences. */
  description?: React.ReactNode;
  /** The machine's own words (an error, the current step's output), as sent. */
  detail?: string | null;
  /** A command to run somewhere, with its copy button. */
  command?: { label: string; text: string } | null;
  /** The way back (buttons). */
  action?: React.ReactNode;
  className?: string;
}

/**
 * What a remote screen (a desktop, a browser, a phone) shows while it has no
 * picture: what is happening, why, and the way back. Never a bare spinner.
 */
export const ScreenState: React.FC<ScreenStateProps> = ({
  working = false,
  icon,
  title,
  description,
  detail,
  command,
  action,
  className
}) => (
  <div
    role="status"
    className={cn(
      "flex h-full w-full flex-col items-center overflow-y-auto px-5 py-6 text-center animate-fade-in motion-reduce:animate-none short:py-3",
      className
    )}
  >
    {/* `my-auto`, not `justify-center`: a state taller than its screen scrolls from its top. */}
    <div className="my-auto flex w-full max-w-md flex-col items-center gap-4 short:gap-2.5">
      {working ? (
        <ActivityPulse size={22} />
      ) : icon ? (
        <span aria-hidden className="flex shrink-0 text-neutral-500 short:hidden">
          {icon}
        </span>
      ) : null}
      <div className="flex max-w-sm flex-col gap-1">
        <p className="text-read font-medium text-neutral-100">{title}</p>
        {description && <p className="text-ui text-pretty text-neutral-400 [overflow-wrap:anywhere]">{description}</p>}
      </div>
      {detail && (
        <pre className="max-h-40 w-full select-text overflow-auto whitespace-pre-wrap rounded-md bg-neutral-900 px-3 py-2.5 text-left font-mono text-xs text-neutral-300 [overflow-wrap:anywhere]">
          {detail}
        </pre>
      )}
      {command && (
        <div className="flex w-full flex-col gap-1.5 text-left">
          <span className="text-xs font-medium text-neutral-400">{command.label}</span>
          <div className="flex items-start gap-1 rounded-md bg-neutral-900 py-1 pl-3 pr-1">
            <code className="min-w-0 flex-1 select-all py-1.5 font-mono text-xs text-neutral-200 [overflow-wrap:anywhere]">
              {command.text}
            </code>
            <CopyButton value={command.text} label="Copy the command" size="sm" />
          </div>
        </div>
      )}
      {action && <div className="flex flex-wrap items-center justify-center gap-2">{action}</div>}
    </div>
  </div>
);
