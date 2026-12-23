import React from "react";

export interface EmptyStateProps {
  icon?: React.ReactNode;
  title: string;
  description?: string;
  /** The way out of the empty state (a button), under the copy. */
  action?: React.ReactNode;
}

/** Centered placeholder used by empty panels across the app. */
export const EmptyState: React.FC<EmptyStateProps> = ({ icon, title, description, action }) => (
  <div className="flex h-full min-h-0 flex-col items-center justify-center gap-3 overflow-y-auto p-6 text-center sm:p-8 short:gap-2 short:!p-4">
    {icon && <div className="shrink-0 text-neutral-700 short:hidden">{icon}</div>}
    <div className="max-w-sm space-y-1">
      <p className="text-sm font-medium text-neutral-300 [overflow-wrap:anywhere]">{title}</p>
      {description && <p className="text-xs leading-relaxed text-neutral-500 [overflow-wrap:anywhere]">{description}</p>}
    </div>
    {action && <div className="mt-1 flex flex-wrap items-center justify-center gap-2">{action}</div>}
  </div>
);
