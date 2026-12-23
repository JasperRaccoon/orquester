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
import { Glide, Tooltip } from "../ui";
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
  <Tooltip label={tooltip ?? title} side="right">
    <button
      type="button"
      aria-label={title}
      data-sidebar-view={view}
      data-glide={active ? "" : undefined}
      aria-pressed={active}
      onClick={onClick}
      className={cn(
        "relative inline-flex h-10 w-10 shrink-0 items-center justify-center rounded-lg transition-[color,background-color,transform] duration-150",
        "active:scale-95 motion-reduce:active:scale-100",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        active
          ? "text-accent"
          : "text-neutral-400 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-100 active:bg-neutral-800/60"
      )}
    >
      <Icon size={19} strokeWidth={1.75} aria-hidden />
      {badge && (
        <span
          aria-hidden
          className={cn(
            "absolute right-1.5 top-1.5 h-2 w-2 animate-fade-in rounded-full ring-2 ring-neutral-900 motion-reduce:animate-none",
            badge === "warn" ? "bg-warn" : "bg-danger"
          )}
        />
      )}
    </button>
  </Tooltip>
);

/** Buttons sharing one selection, which slides between them. */
const ActivityGroup: React.FC<{ active: string | null; children: React.ReactNode }> = ({ active, children }) => (
  <div className="relative flex flex-col gap-1">
    <Glide active={active} className="rounded-lg bg-accent-solid/15" />
    {children}
  </div>
);

/**
 * The desktop sidebar's leftmost column, in two groups. First one button per
 * sidebar view — the projects tree, workflows, Agent Profiles. Then the
 * server-level views — Knowledge and Devices while their plugins are on, and
 * Usage — which show in the main area (pressed while they show; a second click
 * goes back to the project); both groups can have one showing. Settings is at
 * the bottom.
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
        "flex w-14 shrink-0 flex-col items-center gap-4 overflow-y-auto py-2",
        "[scrollbar-width:none] short:gap-1 [&::-webkit-scrollbar]:hidden",
        // Over the overlay panel's backdrop, so it stays the way to close it.
        overlay && "relative z-50 bg-neutral-900"
      )}
    >
      <ActivityGroup active={panelShowing ? view : null}>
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
      </ActivityGroup>
      <ActivityGroup active={knowledgeOpen ? "knowledge" : devicesOpen ? "devices" : usageOpen ? "usage" : null}>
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
      </ActivityGroup>
      <div className="flex-1" />
      <ActivityButton title="Settings" Icon={Settings} onClick={() => setSettingsOpen(true)} />
    </nav>
  );
};
