import React from "react";
import { LayoutGrid, Square } from "lucide-react";
import { Segmented, type SegmentedOption } from "../ui";
import { useAppStore, useViewMode } from "../../store/app";
import type { ViewMode } from "../../lib/view-mode";

const MODES: ReadonlyArray<SegmentedOption<ViewMode>> = [
  { value: "tabs", label: "Tab view", icon: <Square size={13} />, iconOnly: true },
  { value: "grid", label: "Grid view", icon: <LayoutGrid size={13} />, iconOnly: true }
];

/**
 * Switches the current project's main panel between the one-tab-at-a-time view
 * and the all-tabs-at-once grid. Desktop-only; the choice is per-project and
 * persisted client-side.
 */
export const ViewModeToggle: React.FC = () => {
  const viewMode = useViewMode();
  const setViewMode = useAppStore((s) => s.setViewMode);
  return <Segmented size="sm" label="View mode" value={viewMode} options={MODES} onChange={setViewMode} />;
};
