/**
 * Open the agent-config editor from anywhere in its page without holding a
 * ref to it. The editor is mounted ONCE, by Settings → Agent config
 * (`AgentProfileEditorHost` in `settings/AgentConfigSettings.tsx`).
 */

import type { AgentProfileAgentId, ProfileItemKind } from "@orquester/api";
import { listenerSet } from "../../../lib/listeners";

export type AgentProfileEditorRequest =
  /** "+ Add" → a kind. For skills and commands the editor offers Write · Git URL · Upload · Copy from agent. */
  | { mode: "create"; agent: AgentProfileAgentId; kind: ProfileItemKind }
  /** A row's Edit. */
  | { mode: "edit"; agent: AgentProfileAgentId; itemId: string }
  /** The instructions card. */
  | { mode: "instructions"; agent: AgentProfileAgentId };

/** Tells the panel what the editor saved, so it can reveal the item. */
export interface AgentProfileEditorSaved {
  agent: AgentProfileAgentId;
  itemIds: string[];
  notes: string[];
}

const listeners = listenerSet<[request: AgentProfileEditorRequest]>();
const savedListeners = listenerSet<[saved: AgentProfileEditorSaved]>();

/** Ask the mounted editor to open; `false` when no editor host is mounted. */
export const openAgentProfileEditor = listeners.emit;

/** Editor hosts subscribe; returns the unsubscribe. */
export const subscribeAgentProfileEditor = listeners.subscribe;

export const notifyAgentProfileEditorSaved = savedListeners.emit;
export const subscribeAgentProfileEditorSaved = savedListeners.subscribe;
