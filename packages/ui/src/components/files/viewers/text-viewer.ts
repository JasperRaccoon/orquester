import { useEffect, useRef } from "react";

/** Where a search result points inside a file. */
export interface FileJump {
  /** 1-based line to jump to. */
  jumpToLine?: number;
  /** 0-based char offset within the jump line to select the match from. */
  jumpToColumn?: number;
  /** Length (chars) of the match to select. */
  jumpLength?: number;
  /** Changes on every search-result open, so opening the same result again jumps again. */
  jumpNonce?: number;
}

export interface TextViewerProps extends FileJump {
  path: string;
  onBack: () => void;
}

export const baseName = (path: string) => path.slice(path.lastIndexOf("/") + 1);

/** A rendered view has no lines: a new search result for a file already open shows its source. */
export function useSourceOnJump({ jumpToLine, jumpNonce }: FileJump, showSource: () => void): void {
  const last = useRef(jumpNonce);
  const show = useRef(showSource);
  show.current = showSource;
  useEffect(() => {
    if (jumpNonce === last.current) return;
    last.current = jumpNonce;
    if (jumpToLine != null) show.current();
  }, [jumpNonce, jumpToLine]);
}
