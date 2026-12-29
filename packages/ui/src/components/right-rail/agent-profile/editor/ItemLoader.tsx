import React, { useCallback, useEffect, useState } from "react";

import { EditorShell } from "./EditorShell";
import { isAbort, profileError, type ProfileErrorInfo } from "./errors";
import { Banner, SmallButton } from "./fields";
import { FormLoading } from "./ImportSources";

type ItemLoad<T> = { status: "loading" } | ({ status: "error" } & ProfileErrorInfo) | { status: "loaded"; item: T; seq: number };

/**
 * Edit: read the item's editable detail first, then open its editor on it. `read` is memoized by
 * the caller: a new one reads again. The editor's `reload` ("Changed on disk" → Reload) reads it
 * again and starts the form over.
 */
export function ItemLoader<T>({ read, subtitle, children }: {
  read: (signal: AbortSignal) => Promise<T>;
  subtitle?: string;
  children: (item: T, reload: () => void) => React.ReactNode;
}): React.ReactElement {
  const [load, setLoad] = useState<ItemLoad<T>>({ status: "loading" });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    setLoad({ status: "loading" });
    read(controller.signal).then(
      (item) => setLoad({ status: "loaded", item, seq: attempt }),
      (error) => {
        if (controller.signal.aborted || isAbort(error)) return;
        setLoad({ status: "error", ...profileError(error) });
      }
    );
    return () => controller.abort();
  }, [read, attempt]);

  const reload = useCallback(() => setAttempt((n) => n + 1), []);

  if (load.status === "loaded") return <React.Fragment key={load.seq}>{children(load.item, reload)}</React.Fragment>;
  const gone = load.status === "error" && load.code === "ITEM_NOT_FOUND";
  return (
    <EditorShell title="Edit" subtitle={subtitle} primary={null} cancelLabel="Close">
      {load.status === "loading" ? (
        <FormLoading label="Reading the item" />
      ) : (
        <Banner
          tone="error"
          title={gone ? "It is gone" : "Couldn't read it"}
          actions={gone ? undefined : <SmallButton onClick={reload}>Retry</SmallButton>}
        >
          {load.message}
        </Banner>
      )}
    </EditorShell>
  );
}
