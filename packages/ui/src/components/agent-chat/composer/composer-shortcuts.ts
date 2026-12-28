/**
 * The chords live in `lib/agent-chat/keybindings.logic.ts`, the single source.
 * This is the DOM half: finding the control a command names, and its printed
 * label.
 */

import {
  chatShortcutLabel,
  composerControlSelector,
  isOperableControl,
  type ComposerControlCommand
} from "../../../lib/agent-chat/keybindings.logic";
import { isAppleLike } from "../primitives";

/**
 * The chord to print beside a control, already resolved for this platform, or
 * `null` when the command has no chord. Pass it to `Kbd` as children — the
 * label is platform-resolved text, not a neutral `mod+…` combo.
 */
export function shortcutLabelFor(
  command: ComposerControlCommand,
  apple = isAppleLike()
): string | null {
  return chatShortcutLabel({ kind: "control", command }, apple);
}

/**
 * The first enabled, visible, non-inert control advertising `command`.
 *
 * The selector and the operability rule both come from the shared module, so a
 * control that moves into an overflow menu keeps working and a menu that
 * absorbs two controls can carry both tokens (the attribute is
 * space-separated, matched with `~=`).
 */
export function findComposerShortcutTarget(
  shell: ParentNode | null | undefined,
  command: ComposerControlCommand
): HTMLElement | null {
  if (!shell) return null;
  const candidates = Array.from(
    shell.querySelectorAll<HTMLElement>(composerControlSelector(command))
  );
  return candidates.find((element) => isOperableControl(element)) ?? null;
}
