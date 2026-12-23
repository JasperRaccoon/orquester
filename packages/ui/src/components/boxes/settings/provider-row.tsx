import React from "react";
import { ChevronDown } from "lucide-react";

import { cn } from "../../../lib/cn";

/** A provider's row opens its setup in place; the chevron says so. */
export const PROVIDER_ROW =
  "group/row flex min-w-0 flex-1 basis-48 items-center gap-3 rounded-md text-left focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:min-h-10";

export const RowChevron: React.FC<{ open: boolean }> = ({ open }) => (
  <ChevronDown
    size={14}
    aria-hidden
    className={cn(
      "shrink-0 text-neutral-500 transition-transform duration-200 ease-out-expo motion-reduce:transition-none can-hover:group-hover/row:text-neutral-200",
      open && "rotate-180"
    )}
  />
);
