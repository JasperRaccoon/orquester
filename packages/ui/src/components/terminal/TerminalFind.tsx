import React, { useEffect, useRef, useState } from "react";
import { ArrowDown, ArrowUp, X } from "lucide-react";
import type { Terminal } from "@xterm/xterm";
import { isAppleLike, shortcutKeys } from "../agent-chat/primitives/shortcut";
import { isComposingKey } from "../../lib/ime";
import { IconButton, Input } from "../ui";
import { findInTerminal, MAX_MATCHES, stepMatch } from "./terminal-search";

/** ⌘F on Apple platforms, Ctrl+Shift+F elsewhere (plain Ctrl+F is the shell's "forward one character"). */
export const isFindShortcut = (event: Pick<KeyboardEvent, "code" | "altKey" | "metaKey" | "ctrlKey" | "shiftKey">): boolean =>
  event.code === "KeyF" && !event.altKey && (isAppleLike() ? event.metaKey && !event.ctrlKey : event.ctrlKey && event.shiftKey);

const listeners = new Map<string, () => void>();

/** Open the find bar of a mounted terminal (the phone key bar has no other way to it). */
export function openTerminalFind(sessionId: string): void {
  listeners.get(sessionId)?.();
}

/** `onOpen` runs when {@link openTerminalFind} asks for this session. */
export function useTerminalFindRequests(sessionId: string, onOpen: () => void): void {
  const latest = useRef(onOpen);
  latest.current = onOpen;
  useEffect(() => {
    const open = () => latest.current();
    listeners.set(sessionId, open);
    return () => {
      if (listeners.get(sessionId) === open) listeners.delete(sessionId);
    };
  }, [sessionId]);
}

/**
 * Find in the scrollback: starts at the newest hit, Enter goes up to older
 * ones, Shift+Enter down. The hit is xterm's own selection, so it can be
 * copied as it stands.
 */
export const TerminalFind: React.FC<{
  getTerminal: () => Terminal | null;
  onClose: () => void;
  inputRef: React.RefObject<HTMLInputElement>;
}> = ({ getTerminal, onClose, inputRef }) => {
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<{ index: number; total: number } | null>(null);

  // The buffer is read at each step: output keeps arriving while the bar is open.
  const go = (text: string, direction: -1 | 1, fromSelection: boolean) => {
    const term = getTerminal();
    if (!term) return;
    const buffer = term.buffer.active;
    const matches = findInTerminal(buffer.length, term.cols, (index) => buffer.getLine(index), text);
    const at = fromSelection ? term.getSelectionPosition()?.start : undefined;
    const index = stepMatch(matches, at ? { row: at.y, column: at.x } : null, direction);
    const match = matches[index];
    if (match) {
      term.select(match.column, match.row, match.length);
      // Off screen: bring it to the middle, not to an edge.
      if (match.row < buffer.viewportY || match.row >= buffer.viewportY + term.rows) {
        term.scrollToLine(Math.max(0, match.row - Math.floor(term.rows / 2)));
      }
    } else {
      term.clearSelection();
    }
    setFound(text ? { index, total: matches.length } : null);
  };

  const count = !found ? "" : found.total === 0 ? "No results" : `${found.index + 1} of ${found.total}${found.total === MAX_MATCHES ? "+" : ""}`;

  return (
    <div
      role="search"
      aria-label="Find in the terminal"
      onKeyDown={(event) => {
        if (isFindShortcut(event)) {
          // Asked again from inside the bar: start over with the word, not the browser's own find.
          event.preventDefault();
          event.stopPropagation();
          inputRef.current?.select();
          return;
        }
        if (event.key !== "Escape" || isComposingKey(event)) return;
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
      className="absolute right-3 top-3 z-20 flex max-w-[calc(100%-1.5rem)] animate-pop-in items-center gap-0.5 rounded-lg border border-neutral-700/80 bg-neutral-900 p-1 shadow-lg motion-reduce:animate-none"
    >
      <Input
        ref={inputRef}
        autoFocus
        type="text"
        value={query}
        aria-label="Find text"
        placeholder="Find"
        autoComplete="off"
        autoCapitalize="off"
        spellCheck={false}
        onChange={(event) => {
          setQuery(event.target.value);
          go(event.target.value, -1, false);
        }}
        onKeyDown={(event) => {
          if (event.key !== "Enter" || isComposingKey(event)) return;
          event.preventDefault();
          go(query, event.shiftKey ? 1 : -1, true);
        }}
        className="h-7 w-44 border-transparent bg-transparent px-2 coarse:h-10"
      />
      <span role="status" className="min-w-16 shrink-0 px-1 text-right text-xs tabular-nums text-neutral-400">
        {count}
      </span>
      <IconButton label="Previous match" shortcut={shortcutKeys("enter").join("")} disabled={!found?.total} onClick={() => go(query, -1, true)}>
        <ArrowUp size={14} />
      </IconButton>
      <IconButton label="Next match" shortcut={shortcutKeys("shift+enter").join(" ")} disabled={!found?.total} onClick={() => go(query, 1, true)}>
        <ArrowDown size={14} />
      </IconButton>
      <IconButton label="Close find" shortcut={shortcutKeys("escape").join("")} onClick={onClose}>
        <X size={14} />
      </IconButton>
    </div>
  );
};
