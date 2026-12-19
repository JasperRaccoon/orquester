/**
 * Every panel the rail's registry knows — all of them are a phone's sections.
 * "profile" is the Agent Profiles library (agent profiles spec §5.1); the
 * per-agent global config editor that held the id before is Settings → Agent
 * config, so a stale stored "profile" now opens the library.
 */
export type RightRailPanelId = "prompts" | "history" | "workflows" | "profile" | "device" | "secrets";

/**
 * The panels the desktop dock hosts: the ones about the visible chat. Workflows
 * live in the left sidebar on desktop (`sidebar/ActivityBar.tsx`). "device" is
 * the visible chat's devices (Device simulators plugin; shown only while it is on).
 * "secrets" is the project's and the global secrets (Secrets management plugin; shown only while it is on).
 */
export type DockPanelId = "prompts" | "history" | "device" | "secrets";

/** What every panel receives from the rail — docked on desktop, inside the sheet on mobile. */
export interface RightRailPanelProps {
  /** The chat the panel acts on: the visible chat tab (the focused grid cell), or `null`. */
  sessionId: string | null;
  /** The open project's directory. */
  projectPath: string;
  /** Docked beside the tab content (desktop), or inside the mobile bottom sheet. */
  variant: "docked" | "sheet";
  /** An Insert or a Send landed — a phone goes back to the chat on it. */
  onDelivered?: () => void;
}
