import React from "react";
import { Boxes, ChartNoAxesColumn, Settings, TabletSmartphone, Waypoints, type LucideIcon } from "lucide-react";
import { KNOWLEDGE_GRAPH_PLUGIN_ID } from "@orquester/api";
import { cn } from "../../lib/cn";
import { useDevicesEnabled } from "../../lib/devices/hooks";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { useAppStore } from "../../store/app";
import { useAgentSessions } from "../attention";
import { RIGHT_RAIL_PANEL_REGISTRY } from "../right-rail/panels";
import { useGateAttention } from "../../lib/workflows/gate-hooks";
import { useWorkflowAttention } from "../workflows/runs/WorkflowAttention";
import {
  clickSidebarView,
  useSidebarCollapsed,
  useSidebarOverlayOpen,
  useSidebarView,
  type SidebarView
} from "./sidebar-view";

const ITEMS: ReadonlyArray<{ id: SidebarView; title: string; Icon: LucideIcon }> = [
  { id: "projects", title: "Projects & agents", Icon: Boxes },
  { id: "workflows", title: RIGHT_RAIL_PANEL_REGISTRY.workflows.title, Icon: RIGHT_RAIL_PANEL_REGISTRY.workflows.Icon },
  { id: "profile", title: RIGHT_RAIL_PANEL_REGISTRY.profile.title, Icon: RIGHT_RAIL_PANEL_REGISTRY.profile.Icon }
];

const ActivityButton: React.FC<{
  title: string;
  /** The tooltip, when it says more than the name (how to hide the showing view). */
  tooltip?: string;
  /** The sidebar view this button picks: where focus lands when its overlay panel closes. */
  view?: SidebarView;
  Icon: LucideIcon;
  active?: boolean;
  /** A dot on the icon: something in a view that is not showing wants the user. */
  badge?: "warn" | "danger" | null;
  onClick: () => void;
}> = ({ title, tooltip, view, Icon, active = false, badge = null, onClick }) => (
  <button
    type="button"
    aria-label={title}
    title={tooltip ?? title}
    data-sidebar-view={view}
    aria-pressed={active}
    onClick={onClick}
    className={cn(
      "relative inline-flex h-10 w-10 shrink-0 items-center justify-center rounded-xl transition-colors",
      "active:scale-95 motion-reduce:active:scale-100",
      "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
      active
        ? "bg-neutral-800 text-neutral-50 ring-1 ring-inset ring-neutral-600"
        : "text-neutral-500 hover:bg-neutral-800/60 hover:text-neutral-200"
    )}
  >
    <Icon size={19} aria-hidden />
    {badge && (
      <span
        aria-hidden
        className={cn(
          "absolute right-1.5 top-1.5 h-2 w-2 rounded-full ring-2 ring-neutral-950",
          badge === "warn" ? "bg-warn" : "bg-danger"
        )}
      />
    )}
  </button>
);

/**
 * The desktop sidebar's leftmost column: one button per sidebar view — the
 * projects tree, workflows, Agent Profiles — then, while their plugins are on,
 * Knowledge and Devices, then Usage, and settings at the bottom. None is a
 * sidebar view: each shows its server-level view in the main area (pressed
 * while it shows; a second click goes back to the project).
 * A view that is not showing carries a dot when it holds something that wants
 * the user: an agent blocked on them, a failed workflow run, a workflow gate
 * waiting for their decision. The showing view's button hides the panel and
 * brings it back (`clickSidebarView`); `overlay` is the panel's overlay mode.
 */
export const ActivityBar: React.FC<{ overlay: boolean }> = ({ overlay }) => {
  const view = useSidebarView();
  const collapsed = useSidebarCollapsed();
  const overlayOpen = useSidebarOverlayOpen();
  const panelShowing = overlay ? overlayOpen : !collapsed;
  const setSettingsOpen = useAppStore((s) => s.setSettingsOpen);
  const knowledgeOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, KNOWLEDGE_GRAPH_PLUGIN_ID));
  const knowledgeOpen = useAppStore((s) => s.knowledgeView.open);
  const devicesOn = useDevicesEnabled();
  const devicesOpen = useAppStore((s) => s.devicesFleetOpen);
  const usageOpen = useAppStore((s) => s.usageViewOpen);
  const agentWaiting = useAgentSessions().some((entry) => entry.bucket === "attention");
  const workflowFailed = useWorkflowAttention().length > 0;
  // A gate waiting for the user (spec 2026-11-10 §6.4): a decision only they can make.
  const gateWaiting = useGateAttention().length > 0;

  const badgeOf = (id: SidebarView): "warn" | "danger" | null => {
    if (id === view && panelShowing) return null;
    if (id === "projects" && agentWaiting) return "warn";
    if (id === "workflows" && workflowFailed) return "danger";
    if (id === "workflows" && gateWaiting) return "warn";
    return null;
  };

  return (
    <nav
      aria-label="Sidebar views"
      className={cn(
        // The shell already pads the safe-area insets (a landscape notch on
        // this edge included), so the bar itself stays 3.5rem.
        "flex w-14 shrink-0 flex-col items-center gap-1.5 overflow-y-auto border-r border-neutral-800 bg-neutral-950/50 py-3",
        "[scrollbar-width:none] short:gap-1 short:py-2 [&::-webkit-scrollbar]:hidden",
        // Over the overlay panel's backdrop, so it stays the way to close it.
        overlay && "relative z-50"
      )}
    >
      {ITEMS.map(({ id, title, Icon }) => {
        const active = view === id && panelShowing;
        return (
          <ActivityButton
            key={id}
            title={title}
            tooltip={active ? `${title} — click to hide` : undefined}
            view={id}
            Icon={Icon}
            active={active}
            badge={badgeOf(id)}
            onClick={() => clickSidebarView(id, overlay)}
          />
        );
      })}
      {knowledgeOn && (
        <ActivityButton
          title="Knowledge"
          Icon={Waypoints}
          active={knowledgeOpen}
          onClick={() => {
            const state = useAppStore.getState();
            if (state.knowledgeView.open) state.closeKnowledge();
            else state.openKnowledge();
          }}
        />
      )}
      {devicesOn && (
        <ActivityButton
          title="Devices"
          Icon={TabletSmartphone}
          active={devicesOpen}
          onClick={() => {
            const state = useAppStore.getState();
            if (state.devicesFleetOpen) state.closeDevicesFleet();
            else state.openDevicesFleet();
          }}
        />
      )}
      <ActivityButton
        title="Usage"
        Icon={ChartNoAxesColumn}
        active={usageOpen}
        onClick={() => {
          const state = useAppStore.getState();
          if (state.usageViewOpen) state.closeUsageView();
          else state.openUsageView();
        }}
      />
      <div className="min-h-2 flex-1" />
      <ActivityButton title="Settings" Icon={Settings} onClick={() => setSettingsOpen(true)} />
    </nav>
  );
};
