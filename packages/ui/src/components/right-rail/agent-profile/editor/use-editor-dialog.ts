/**
 * What the host of an editor dialog holds: the env its body reads, the
 * `EditorFrame` props, and the guard that asks before unsaved changes are
 * discarded.
 */

import { useCallback, useMemo, useRef, useState } from "react";

import { useApi } from "../../../../context/orquester-context";
import { useMediaQuery } from "../../../../hooks/use-media-query";
import { useAppStore } from "../../../../store/app";
import { PHONE_LAYOUT_QUERY } from "../../../workflows/phone/phone-context";
import type { EditorEnv } from "./env";
import type { EditorVariant } from "./layout.logic";

/**
 * `env` stands for Claude and closes when a save lands; a host with an agent or
 * kinds of its own overrides those fields. `close` closes without asking.
 */
export function useEditorDialog(onClose: () => void) {
  const api = useApi();
  const connected = useAppStore((state) => state.connectionStatus === "connected");
  const variant: EditorVariant = useMediaQuery(PHONE_LAYOUT_QUERY) ? "phone" : "desktop";
  const [confirmingDiscard, setConfirming] = useState(false);
  const dirty = useRef(false);
  const saving = useRef(false);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  const close = useCallback(() => {
    dirty.current = false;
    closeRef.current();
  }, []);
  const env = useMemo<EditorEnv>(
    () => ({
      agent: "claude",
      api,
      variant,
      connected,
      // A save in flight is not "unsaved changes": it closes, and its outcome
      // lands in the panel's notice.
      requestClose: () => {
        if (dirty.current && !saving.current) setConfirming(true);
        else closeRef.current();
      },
      finish: close,
      setDirty: (value) => {
        dirty.current = value;
      },
      setSaving: (value) => {
        saving.current = value;
      },
      switchKind: () => undefined
    }),
    [api, variant, connected, close]
  );
  const frame = {
    variant,
    onRequestClose: env.requestClose,
    confirmingDiscard,
    onKeepEditing: () => setConfirming(false),
    onDiscard: () => {
      setConfirming(false);
      close();
    }
  };
  return { env, frame, close };
}
