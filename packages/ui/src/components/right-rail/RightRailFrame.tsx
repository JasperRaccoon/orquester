import React from "react";

import { useIsDesktop } from "../../hooks";
import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import { serverViewOpen, useAppStore, useCurrentContext, type TabContext } from "../../store/app";
import { RightRail } from "./RightRail";
import { RightRailDock } from "./RightRailDock";
import { useDevicesEnabled } from "../../lib/devices/hooks";
import { useSecretFilesEnabled } from "../../lib/secret-files/hooks";
import { useFollowAgentDevices } from "../../lib/devices/use-follow-agent";
import { MobileSectionOverlay } from "./MobileSections";
import { RIGHT_RAIL_PANEL_ORDER, visibleRailPanels } from "./panels";
import {
  rightRailDockFloats,
  rightRailWidthOf,
  setRightRailOpen,
  toggleRightRailPanel,
  useRightRailState
} from "./right-rail-state";
import { SavedPromptEditorHost } from "./saved-prompts/SavedPromptEditorHost";
import type { DockPanelId } from "./types";

/**
 * The open project's directory, or `null`: the landing view (nothing open) and
 * a workspace's to-do context have no project.
 */
function openProjectPathOf(ctx: TabContext | null): string | null {
  return ctx?.kind === "project" ? ctx.project.path : null;
}

/** {@link openProjectPathOf} the current context — the source `MainView` renders from. */
export function useOpenProjectPath(): string | null {
  return openProjectPathOf(useCurrentContext());
}

export interface RightRailRowProps {
  /** The tab content (`MainView`). */
  children: React.ReactNode;
  /** The open project on a desktop viewport; `null` shows neither the rail nor the dock. */
  projectPath: string | null;
  /** The docked panel, or `null` with the dock closed. */
  open: DockPanelId | null;
  /** The docked panel's stored width (px). */
  width: number;
  /** The panels the rail offers (default: all of them). */
  panels?: readonly DockPanelId[];
  /**
   * Drawn over the tab content (the row is its containing block): a phone's
   * section, full screen (`MobileSections.tsx`).
   */
  overlay?: React.ReactNode;
  /**
   * Make the tab content its own stacking context (a phone). Without it the
   * chat's own layers — the composer's overlay is `z-20` — painted OVER a
   * section drawn on top of it, and hid the section's last rows. Never on a
   * desktop viewport: there a layer inside the tab content may reach over
   * the dock.
   */
  isolateContent?: boolean;
}

/**
 * Which panels would float over the tab content in a row this wide
 * (`rightRailDockFloats`: a tablet in portrait, a phone in landscape — both get
 * the desktop layout with a left sidebar; squeezed beside the content there,
 * the dock came down to a sliver its own title and buttons no longer fit in).
 * A string, so the row re-renders only when the answer changes, never on
 * every pixel of a window resize.
 */
const FLOATING_PANELS: readonly DockPanelId[] = ["prompts", "history", "device", "secrets"];
const floatingPanelsAt = (rowWidth: number): string =>
  FLOATING_PANELS.filter((panel) => rightRailDockFloats(rowWidth, panel)).join(" ");

const closeDock = (): void => setRightRailOpen(null);

/** How long a closed dock stays drawn, sliding away over the content (`RightRailDock`'s exit). */
export const DOCK_EXIT_MS = 160;

/** Whether the user asked for less motion (or there is no way to know: no motion). */
function reducedMotion(): boolean {
  return typeof window === "undefined" || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches !== false;
}

/**
 * What the row draws of the dock, a moment behind what is open: a panel that
 * just closed is still drawn while it slides away, and one opened from its
 * button (not already open when the row appeared) slides in. The tab content
 * takes its new width once, in the frame the dock opens or closes; only the
 * dock, over the frame, moves after that.
 */
function useDockPresence(open: DockPanelId | null, available: boolean): {
  panel: DockPanelId | null;
  leaving: boolean;
  arrive: boolean;
} {
  const [leaving, setLeaving] = React.useState<DockPanelId | null>(null);
  // The previous render's answer, so the closing render itself already keeps the panel.
  const [before, setBefore] = React.useState({ open, available });
  const [arrive, setArrive] = React.useState(false);
  if (before.open !== open || before.available !== available) {
    setBefore({ open, available });
    setArrive(before.available && before.open === null && open !== null);
    setLeaving(available && before.available && open === null && !reducedMotion() ? before.open : null);
  }
  React.useEffect(() => {
    if (leaving === null) return undefined;
    const timer = setTimeout(() => setLeaving(null), DOCK_EXIT_MS);
    return () => clearTimeout(timer);
  }, [leaving]);
  return { panel: open ?? leaving, leaving: open === null && leaving !== null, arrive };
}

/**
 * The row under the top bar: `[tab content | dock | rail]`, and on a phone a
 * section drawn over the tab content. In a row too narrow for the dock beside
 * the content, the dock floats over the content's right edge over a scrim
 * that closes it.
 *
 * `children` always renders FIRST, in the same element, whatever else is
 * shown: moving the `MainView` in the tree would remount every tab — every
 * terminal and chat stream with it. And because it arrives as a prop, a width
 * drag that re-renders this row every frame never re-renders the tabs.
 */
export const RightRailRow: React.FC<RightRailRowProps> = ({
  children,
  projectPath,
  open,
  width,
  panels,
  overlay,
  isolateContent = false
}) => {
  const rowRef = React.useRef<HTMLDivElement | null>(null);
  const [measureRow, floatingPanels] = useElementWidth<HTMLDivElement, string>(floatingPanelsAt);
  const setRow = React.useCallback(
    (node: HTMLDivElement | null) => {
      rowRef.current = node;
      measureRow(node);
    },
    [measureRow]
  );
  const dock = useDockPresence(open, projectPath !== null);
  // A panel on its way out keeps the width it had (each panel stores its own).
  const drawnWidth = React.useRef(width);
  if (open !== null) drawnWidth.current = width;
  const floating = projectPath !== null && dock.panel !== null && (floatingPanels?.split(" ").includes(dock.panel) ?? false);
  return (
    <div
      ref={setRow}
      className={cn(
        "relative flex min-h-0 min-w-0 flex-1 overflow-hidden md:gap-1.5 md:pb-1.5 short:!pb-0",
        // With no rail beside it, the pane keeps the frame's margin itself.
        projectPath === null && "md:pr-1.5",
        // The tab content is a pane on the shell's frame; a phone gives it the whole screen.
        "md:[&>:first-child]:rounded-xl md:[&>:first-child]:border md:[&>:first-child]:border-neutral-800",
        isolateContent && "[&>:first-child]:isolate"
      )}
    >
      {children}
      {overlay}
      {floating ? (
        // Not a control of its own (the rail button and Escape close the
        // panel too): a click beside the floating panel puts it away.
        <div
          aria-hidden
          data-right-rail-scrim=""
          onClick={closeDock}
          className={cn(
            "absolute bottom-1.5 left-0 right-11 top-0 z-20 rounded-xl bg-black/50 animate-fade-in motion-reduce:animate-none short:bottom-0",
            dock.leaving && "pointer-events-none opacity-0 transition-opacity duration-150"
          )}
        />
      ) : null}
      {projectPath !== null && dock.panel !== null ? (
        <RightRailDock
          panel={dock.panel}
          projectPath={projectPath}
          width={drawnWidth.current}
          arrive={dock.arrive}
          leaving={dock.leaving}
          rowRef={rowRef}
          floating={floating}
          onClose={closeDock}
        />
      ) : null}
      {projectPath !== null ? (
        <RightRail open={open} panels={panels} onToggle={toggleRightRailPanel} />
      ) : null}
    </div>
  );
};

/**
 * {@link RightRailRow} wired to the app: the rail — and the dock, while a
 * panel is open — appears only on desktop and only with a project open. Phones
 * reach the same panels through the bottom section bar, which shows them over
 * the tab content (`MobileSections.tsx`). The server-level views (Knowledge,
 * the Devices fleet) belong to no project, so neither shows beside them.
 */
export const RightRailFrame: React.FC<{ children: React.ReactNode }> = ({ children }) => {
  const isDesktop = useIsDesktop();
  const openProjectPath = useOpenProjectPath();
  const serverView = useAppStore(serverViewOpen);
  const projectPath = serverView ? null : openProjectPath;
  const railState = useRightRailState();
  // Devices: the Device panel exists only while its plugin is on.
  const devicesOn = useDevicesEnabled();
  // Secrets: the panel exists only while the Secrets management plugin is on.
  const secretsOn = useSecretFilesEnabled();
  const panels = React.useMemo(
    () => visibleRailPanels(RIGHT_RAIL_PANEL_ORDER, { devices: devicesOn, secrets: secretsOn }),
    [devicesOn, secretsOn]
  );
  const open = railState.open !== null && panels.includes(railState.open) ? railState.open : null;
  // Devices §10.2: the rail opens on a device an agent opened for the visible chat (desktop only).
  useFollowAgentDevices(devicesOn && isDesktop && projectPath !== null);
  return (
    <RightRailRow
      projectPath={isDesktop ? projectPath : null}
      open={open}
      width={open ? rightRailWidthOf(railState, open) : railState.width}
      panels={panels}
      overlay={<MobileSectionOverlay projectPath={isDesktop ? null : projectPath} />}
      isolateContent={!isDesktop}
    >
      {children}
    </RightRailRow>
  );
};

/**
 * The panels' editors, each mounted once, so every variant of a panel (docked,
 * or a phone's section) opens them through their bridges
 * (`saved-prompts/editor-bridge.ts`). The saved-prompt editor needs an open
 * project. (The agent-config editor is mounted by Settings → Agent config.)
 */
export const RightRailEditorHost: React.FC = () => {
  const projectPath = useOpenProjectPath();
  return projectPath !== null ? <SavedPromptEditorHost /> : null;
};
