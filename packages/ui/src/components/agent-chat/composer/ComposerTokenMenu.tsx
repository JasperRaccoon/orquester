import React from "react";
import { Folder, SlidersHorizontal, Sparkles, SquareSlash, Target } from "lucide-react";

import { cn } from "../../../lib/cn";
import { FileTypeIcon } from "../../../icons/files";
import { Kbd } from "../primitives";
import type { ComposerMenuItem } from "./composer-menu";

export interface ComposerTokenMenuProps {
  items: readonly ComposerMenuItem[];
  /** What is typed after the trigger: the letters each row matched on are lit. */
  query: string;
  highlightedIndex: number;
  /** Hovering moves the highlight, so the pointer and the keyboard agree. */
  onHighlight: (index: number) => void;
  onPick: (item: ComposerMenuItem) => void;
  /** Rendered instead of the list while a path search is in flight. */
  loading?: boolean;
  emptyLabel: string;
  id: string;
}

function iconFor(item: ComposerMenuItem): React.ReactNode {
  switch (item.type) {
    case "path":
      return item.pathKind === "dir" ? <Folder size={14} aria-hidden /> : <FileTypeIcon name={item.label} size={14} />;
    case "host-command":
      // The goal chip's glyph (goals §8.2), so `/goal` reads as that feature.
      return item.command === "goal" ? <Target size={14} aria-hidden /> : <SlidersHorizontal size={14} aria-hidden />;
    case "provider-command":
      return <SquareSlash size={14} aria-hidden />;
    case "skill":
      return <Sparkles size={14} aria-hidden />;
  }
}

/** What a command takes after its name. */
function hintOf(item: ComposerMenuItem): string | undefined {
  if (item.type === "host-command") return item.hint;
  if (item.type === "provider-command") return item.command.input?.hint;
  return undefined;
}

/** The run of `text` the query names, else its letters in order; empty when it matched on something else. */
function matchedLetters(text: string, query: string): ReadonlySet<number> {
  const wanted = query.trim().toLowerCase();
  const inText = text.toLowerCase();
  const hits = new Set<number>();
  if (wanted.length === 0) return hits;
  const start = inText.indexOf(wanted);
  if (start !== -1) {
    for (let at = start; at < start + wanted.length; at += 1) hits.add(at);
    return hits;
  }
  let from = 0;
  for (const letter of wanted) {
    const at = inText.indexOf(letter, from);
    if (at === -1) return new Set();
    hits.add(at);
    from = at + 1;
  }
  return hits;
}

function Matched({ text, query }: { text: string; query: string }): React.ReactElement {
  const hits = matchedLetters(text, query);
  if (hits.size === 0) return <>{text}</>;
  const parts: React.ReactNode[] = [];
  let run = "";
  let lit = false;
  const flush = (): void => {
    if (run) parts.push(lit ? <span key={parts.length} className="font-medium text-accent">{run}</span> : run);
    run = "";
  };
  for (let at = 0; at < text.length; at += 1) {
    if (hits.has(at) !== lit) {
      flush();
      lit = !lit;
    }
    run += text[at];
  }
  flush();
  return <>{parts}</>;
}

/**
 * The token overlay — the `@`, `/` and `$` menus (§4.6.7, §7.4).
 *
 * It sits **above** the composer rather than over the timeline: the composer
 * is pinned to the bottom of the view, so a menu below it would be off screen.
 * It is a `listbox` the textarea owns through `aria-activedescendant`, never a
 * focus trap — **focus stays in the textarea the whole time**, which is what
 * lets the user keep typing to narrow the list.
 *
 * The highlight follows the pointer as well as the arrow keys, so hovering one
 * row and pressing Enter can never commit a different one.
 */
export function ComposerTokenMenu({
  items,
  query,
  highlightedIndex,
  onHighlight,
  onPick,
  loading,
  emptyLabel,
  id
}: ComposerTokenMenuProps): React.ReactElement {
  const listRef = React.useRef<HTMLDivElement>(null);

  // Keep the highlighted row in view when the arrow keys walk past the edge.
  React.useEffect(() => {
    const node = listRef.current?.querySelector<HTMLElement>('[data-highlighted="true"]');
    node?.scrollIntoView({ block: "nearest" });
  }, [highlightedIndex]);

  return (
    <div
      data-chat-composer-floating-layer="true"
      // Pointer down must not blur the textarea: the caret is what the
      // insertion is measured against.
      onPointerDown={(event) => event.preventDefault()}
      // Over the transcript, not in the column: opening it moves nothing.
      className="absolute inset-x-0 bottom-full z-20 mb-2 flex animate-menu-in-up flex-col overflow-hidden rounded-xl border border-neutral-700/70 bg-neutral-900 shadow-xl motion-reduce:animate-none"
    >
      <div
        id={id}
        role="listbox"
        aria-label="Composer suggestions"
        ref={listRef}
        // Never taller than a third of the screen: on a phone on its side, or
        // with the keyboard up, 18rem above the composer ran off the top.
        className="ac-scroll-thin max-h-[min(18rem,35dvh)] overflow-y-auto overscroll-contain p-1.5"
      >
        {loading ? (
          <p className="px-2 py-1.5 text-xs text-neutral-400">Searching…</p>
        ) : items.length === 0 ? (
          <p className="px-2 py-1.5 text-xs text-neutral-400">{emptyLabel}</p>
        ) : (
          items.map((item, index) => {
            const highlighted = index === highlightedIndex;
            const hint = hintOf(item);
            return (
              <div
                key={item.id}
                id={`${id}-option-${index}`}
                role="option"
                aria-selected={highlighted}
                data-highlighted={highlighted ? "true" : undefined}
                onMouseEnter={() => onHighlight(index)}
                onClick={() => onPick(item)}
                className={cn(
                  "flex min-h-8 cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1 coarse:min-h-11",
                  highlighted ? "bg-neutral-800 text-neutral-50" : "text-neutral-200"
                )}
              >
                <span className="flex w-4 shrink-0 items-center justify-center text-neutral-400">
                  {iconFor(item)}
                </span>
                {/* One line where there is room; the description drops under the name on a phone. */}
                <span className="flex min-w-0 flex-1 flex-col sm:flex-row sm:items-baseline sm:gap-2">
                  <span className="flex min-w-0 max-w-full items-baseline gap-1.5 sm:max-w-[60%] sm:shrink-0">
                    <span className="truncate text-ui">
                      <Matched text={item.label} query={query} />
                    </span>
                    {hint ? <span className="min-w-0 truncate font-mono text-micro text-neutral-500">{hint}</span> : null}
                  </span>
                  {item.description ? (
                    <span className="min-w-0 truncate text-xs text-neutral-400">{item.description}</span>
                  ) : null}
                </span>
                {item.type === "skill" ? (
                  <span className="shrink-0 text-xs text-neutral-500">
                    {item.skill.scope ? `Skill · ${item.skill.scope}` : "Skill"}
                  </span>
                ) : null}
              </div>
            );
          })
        )}
      </div>
      {items.length > 0 && !loading ? (
        <div
          aria-hidden
          className="flex items-center gap-3 border-t border-neutral-800 px-3.5 py-1.5 text-micro text-neutral-500 coarse:hidden short:hidden"
        >
          <span className="flex items-center gap-1"><Kbd>↑</Kbd><Kbd>↓</Kbd> move</span>
          <span className="flex items-center gap-1"><Kbd>Tab</Kbd> insert</span>
          <span className="flex items-center gap-1"><Kbd>Esc</Kbd> close</span>
        </div>
      ) : null}
    </div>
  );
}
