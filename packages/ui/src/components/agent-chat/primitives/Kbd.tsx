import React from "react";
import { Kbd as KeyCap } from "../../ui/kbd";
import { shortcutKeys } from "./shortcut";

/**
 * A platform-neutral chord — `"mod+k"`, `"shift+enter"` — as one cap per key.
 * `pointer-events-none` because a cap is never the thing you click: the
 * control beside it is.
 */
export function Kbd({ combo }: { combo: string }): React.ReactElement {
  return (
    <span className="pointer-events-none inline-flex select-none items-center gap-1">
      {shortcutKeys(combo).map((key, index) => (
        <KeyCap key={`${key}-${index}`}>{key}</KeyCap>
      ))}
    </span>
  );
}
