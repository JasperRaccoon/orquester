/**
 * The Usage view's header in the top bar (in the project's place while it shows). The ways in are
 * the activity bar and, on a phone, the drawer.
 */

import React from "react";
import { ChartNoAxesColumn, X } from "lucide-react";

import { useAppStore } from "../../store/app";
import { IconButton } from "../ui";

/** The top bar's header while the Usage view shows: its title, and the way back. */
export const UsageHeader: React.FC = () => {
  const close = useAppStore((s) => s.closeUsageView);
  return (
    <div className="flex min-w-0 items-center gap-1">
      <span className="flex min-w-0 items-center gap-2 px-1 text-sm font-medium text-neutral-200">
        <ChartNoAxesColumn size={15} aria-hidden className="shrink-0 text-neutral-400" />
        Usage
      </span>
      <div className="app-no-drag">
        <IconButton label="Close Usage" onClick={close}>
          <X size={15} />
        </IconButton>
      </div>
    </div>
  );
};
