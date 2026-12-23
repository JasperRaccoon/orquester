import React from "react";
import { KEYBOARD_SURFACE_PROPS } from "../../lib/keyboard-surfaces";
// Not the rail's barrel: it also exports the panels, which load lazily.
import { useActiveChatTarget } from "../right-rail/chat-target";
import { useDockKeyboardLayer, useFocusInside } from "../right-rail/dock-keyboard";
import { RIGHT_RAIL_PANEL_REGISTRY } from "../right-rail/panels";
import { dockKeyDownHandler } from "../right-rail/RightRailDock";
import { useOpenProjectPath } from "../right-rail/RightRailFrame";
import type { SidebarView } from "./sidebar-view";

/**
 * A rail panel shown in the desktop sidebar — workflows —
 * under a header with its icon and title. It keeps the dock's contract
 * (`RightRailDock.tsx`): the panel fills the body and scrolls itself, keys
 * typed in it stay in it, and an Escape nothing in it handled goes back to
 * the visible chat's composer. With no project open the panel gets an empty
 * `projectPath`: the workflows panel then lists every workflow and offers no
 * per-project actions.
 */
export const SidebarPanel: React.FC<{ id: Exclude<SidebarView, "projects"> }> = ({ id }) => {
  const { title, Icon, Component } = RIGHT_RAIL_PANEL_REGISTRY[id];
  const [node, setNode] = React.useState<HTMLElement | null>(null);
  const focusInside = useFocusInside(node);
  const otherLayerOpen = useDockKeyboardLayer(focusInside);
  const sessionId = useActiveChatTarget();
  const projectPath = useOpenProjectPath() ?? "";
  const titleId = `sidebar-panel-${id}-title`;

  return (
    <section
      ref={setNode}
      aria-labelledby={titleId}
      tabIndex={-1}
      onKeyDown={dockKeyDownHandler(otherLayerOpen)}
      {...KEYBOARD_SURFACE_PROPS}
      className="flex min-h-0 flex-1 flex-col outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
    >
      <header className="flex h-12 shrink-0 items-center gap-2 px-3 short:h-10">
        <Icon size={16} aria-hidden className="shrink-0 text-neutral-300" />
        <h2 id={titleId} className="min-w-0 truncate text-[15px] font-medium text-neutral-100">
          {title}
        </h2>
      </header>
      {/* Clipped: a panel scrolls its own list, so anything past this box
          (a long notice on a landscape phone) must not paint over the server
          switcher below the panel. */}
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden text-sm">
        <Component sessionId={sessionId} projectPath={projectPath} variant="docked" />
      </div>
    </section>
  );
};
