/**
 * Open the saved-prompt editor from anywhere in the right rail — the Saved
 * prompts panel's "New prompt" and "Edit", and History's "Save as prompt" —
 * without holding a ref to it. The editor is mounted ONCE, by the rail
 * (`SavedPromptEditorHost`), so it opens whichever panel is showing.
 */

import type { SavedPrompt } from "@orquester/api";
import { listenerSet } from "../../../lib/listeners";

export type SavedPromptEditorRequest =
  | {
      mode: "create";
      /** The open project: the editor offers "This project" as a scope when set. */
      projectPath: string | null;
      /** Prefill — History's "Save as prompt" passes the prompt's text as `body`. */
      initial?: {
        title?: string;
        body?: string;
        description?: string;
        tags?: string[];
        /** Defaults to "global". */
        scope?: "global" | "project";
      };
    }
  | {
      mode: "edit";
      projectPath: string | null;
      prompt: SavedPrompt;
    };

/** Editor hosts. */
const listeners = listenerSet<[request: SavedPromptEditorRequest]>();

/**
 * Ask the mounted editor to open. `false` when no editor host is mounted, so
 * the caller can say it is unavailable.
 */
export function openSavedPromptEditor(request: SavedPromptEditorRequest): boolean {
  if (listeners.size === 0) return false;
  listeners.emit(request);
  return true;
}

/** The editor host subscribes; returns the unsubscribe function. */
export const subscribeSavedPromptEditor = listeners.subscribe;

const savedListeners = listenerSet<[prompt: SavedPrompt]>();

/** The editor saved `prompt` (created or edited) — the Saved prompts panel reveals it. */
export function notifySavedPromptSaved(prompt: SavedPrompt): void {
  savedListeners.emit(prompt);
}

/** The panel subscribes; returns the unsubscribe function. */
export const subscribeSavedPromptSaved = savedListeners.subscribe;
