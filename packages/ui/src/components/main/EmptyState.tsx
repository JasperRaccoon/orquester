import React from "react";
import { cn } from "../../lib/cn";
import { Mascot, type MascotMood } from "../ui/mascot";

export interface EmptyStateProps {
  icon?: React.ReactNode;
  /** The app's robot instead of an icon: a whole empty screen, never a panel or a list. */
  mascot?: MascotMood;
  title: string;
  description?: string;
  /** The way out of the empty state (a button), under the copy. */
  action?: React.ReactNode;
}

/** Centered placeholder used by empty panels across the app. */
export const EmptyState: React.FC<EmptyStateProps> = ({ icon, mascot, title, description, action }) => (
  <div className="flex h-full min-h-0 flex-col items-center justify-center gap-3 overflow-y-auto p-6 text-center sm:p-8 short:gap-2 short:!p-4">
    {mascot ? (
      <div className="mb-3 shrink-0 short:hidden">
        <Mascot mood={mascot} size={88} />
      </div>
    ) : (
      icon && <div className="shrink-0 text-neutral-500 short:hidden">{icon}</div>
    )}
    <div className="max-w-sm space-y-1.5">
      <p
        className={cn(
          "text-neutral-100 [overflow-wrap:anywhere]",
          mascot ? "text-title font-semibold" : "text-read font-medium"
        )}
      >
        {title}
      </p>
      {description && <p className="text-ui text-pretty text-neutral-400 [overflow-wrap:anywhere]">{description}</p>}
    </div>
    {action && <div className="mt-1 flex flex-wrap items-center justify-center gap-2">{action}</div>}
  </div>
);
