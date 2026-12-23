import React from "react";
import { WrapText } from "lucide-react";

import { cn } from "../../../../lib/cn";
import { CopyButton } from "../../primitives";
import {
  createIncrementalTreeHighlighter,
  estimateHighlightSize,
  fenceLanguageLabel,
  highlightCache,
  highlightCacheKey,
  highlightCode,
  plainLines,
  type HighlightedLine
} from "./highlight-core";
import { useLanguageParser } from "./languages";
import { inkOf } from "../../../files/code-ink";
import { ChatIconButton } from "../../primitives";

/**
 * A fenced code block (spec §7.3).
 *
 * Two properties are load-bearing and easy to lose:
 *
 *  1. **Lines are mounted individually.** While a message streams, appending a
 *     line must not rebuild the lines above it — otherwise the browser
 *     re-parses and re-styles every token span on every chunk, and the user's
 *     text selection dies with them. Each line is its own keyed element, and a
 *     block that streamed **keeps** this renderer after settling for the same
 *     reason (swapping to a cached blob would clear a live selection).
 *     *T3: `ChatMarkdown.tsx:1039-1073` and the selection comment there.*
 *  2. **The settled result is cached.** Once the message settles, the
 *     highlighted document goes into a size-aware LRU keyed on content +
 *     language + mode, so scrolling a long thread never re-parses anything.
 *     *T3: `ChatMarkdown.tsx:338-357, 1117-1126`.*
 *
 * DELIBERATE DIFFERENCE FROM T3: T3 caches rendered **HTML** and re-injects it
 * with `dangerouslySetInnerHTML`. We cache the token model and render React
 * elements. It is the same saving (the parse, not the DOM build), it keeps the
 * line-mounted guarantee unconditional, and no provider text is ever handed to
 * the browser as HTML.
 */
export interface CodeBlockProps {
  code: string;
  /** The fence's info string, e.g. `ts` or `ts title="a.ts"`. */
  info: string;
  streaming: boolean;
  mode: "light" | "dark";
  /** Controls placed before the wrap and copy buttons (the Mermaid toggle). */
  leadingActions?: React.ReactNode;
  /** A line between the header and the source (why a diagram fell back to code). */
  notice?: React.ReactNode;
  /**
   * Replaces the source view, e.g. a rendered diagram. The header and its copy
   * button stay, still copying the source; the wrap toggle goes, since there
   * is nothing to wrap.
   */
  body?: React.ReactNode;
}

/** What a fence's tag is called; any other tag shows as the agent wrote it. */
const LANGUAGE_NAMES: Record<string, string> = {
  bash: "Shell",
  c: "C",
  cpp: "C++",
  cs: "C#",
  css: "CSS",
  diff: "Diff",
  go: "Go",
  html: "HTML",
  java: "Java",
  javascript: "JavaScript",
  js: "JavaScript",
  json: "JSON",
  jsonc: "JSON",
  jsx: "JSX",
  kotlin: "Kotlin",
  markdown: "Markdown",
  md: "Markdown",
  mermaid: "Mermaid",
  php: "PHP",
  py: "Python",
  python: "Python",
  rb: "Ruby",
  rs: "Rust",
  ruby: "Ruby",
  rust: "Rust",
  sh: "Shell",
  shell: "Shell",
  sql: "SQL",
  swift: "Swift",
  text: "Text",
  toml: "TOML",
  ts: "TypeScript",
  tsx: "TSX",
  txt: "Text",
  typescript: "TypeScript",
  xml: "XML",
  yaml: "YAML",
  yml: "YAML",
  zsh: "Shell"
};

const WRAP_STORAGE_KEY = "orquester.agentChat.codeWrap";

function readWrapPreference(): boolean {
  try {
    return window.localStorage.getItem(WRAP_STORAGE_KEY) === "1";
  } catch {
    // Private windows and blocked site data throw on access, and a code block
    // must render regardless.
    return false;
  }
}

function writeWrapPreference(value: boolean): void {
  try {
    window.localStorage.setItem(WRAP_STORAGE_KEY, value ? "1" : "0");
  } catch {
    // Per-viewer convenience only; losing it costs nothing.
  }
}

const HighlightedLineView = React.memo(function HighlightedLineView({
  line
}: {
  line: HighlightedLine;
}) {
  return (
    <span className="block min-h-[1.4em]">
      {line.map((token, index) => (
        <span
          // A line's token positions are stable as the document grows.
          // eslint-disable-next-line react/no-array-index-key
          key={index}
          style={token.cls === null ? undefined : { color: inkOf(line, index) }}
        >
          {token.text}
        </span>
      ))}
    </span>
  );
});

export const CodeBlock = React.memo(function CodeBlock({
  code,
  info,
  streaming,
  mode,
  leadingActions,
  notice,
  body
}: CodeBlockProps): React.ReactElement {
  const label = fenceLanguageLabel(info);
  const parser = useLanguageParser(info);
  const [wrapped, setWrapped] = React.useState(readWrapPreference);

  // Once a block has streamed it keeps the incremental renderer forever, so a
  // settle never swaps the DOM under a selection.
  const [hasStreamed, setHasStreamed] = React.useState(streaming);
  if (streaming && !hasStreamed) setHasStreamed(true);

  const incremental = React.useMemo(
    () => (parser !== null && hasStreamed ? createIncrementalTreeHighlighter(parser) : null),
    [parser, hasStreamed]
  );

  const lines = React.useMemo<HighlightedLine[]>(() => {
    if (parser === null) return plainLines(code);
    if (incremental !== null) return incremental(code);
    const key = highlightCacheKey(code, label, mode);
    const cached = highlightCache.get(key);
    if (cached !== null) return cached;
    const highlighted = highlightCode(code, parser);
    highlightCache.set(key, highlighted, estimateHighlightSize(code, highlighted));
    return highlighted;
  }, [code, incremental, label, mode, parser]);

  const toggleWrap = React.useCallback(() => {
    setWrapped((value) => {
      writeWrapPreference(!value);
      return !value;
    });
  }, []);

  return (
    <div
      data-language={label}
      data-wrap={wrapped ? "true" : "false"}
      // As wide as the composer: the card pulls out by `--ac-bleed` and its own
      // padding puts the code back on the text's edge (`.ac-column`).
      className="group/code mx-[calc(var(--ac-bleed,0rem)*-1)] my-4 overflow-hidden rounded-lg bg-[rgb(var(--ac-code-surface,var(--n-900)))] ring-1 ring-inset ring-neutral-800/60"
    >
      <div className="flex h-9 select-none items-center justify-between gap-2 pe-2 ps-4">
        <span className="min-w-0 truncate text-xs text-neutral-500">{LANGUAGE_NAMES[label.toLowerCase()] ?? (label || "Text")}</span>
        <span className="flex items-center gap-0.5" role="toolbar" aria-label="Code block actions">
          {leadingActions}
          {body === undefined ? (
            <ChatIconButton
              size="xs"
              label={wrapped ? "Disable line wrap" : "Wrap lines"}
              aria-pressed={wrapped}
              onClick={toggleWrap}
              // Shows under the pointer, or while it is on; always there on touch.
              // The pressed state shows, not just its tooltip: wrapped reads as "on".
              className="aria-pressed:bg-neutral-800 aria-pressed:text-neutral-200 can-hover:opacity-0 can-hover:focus-visible:opacity-100 can-hover:group-hover/code:opacity-100 can-hover:aria-pressed:opacity-100"
            >
              <WrapText size={12} strokeWidth={1.8} aria-hidden />
            </ChatIconButton>
          ) : null}
          {/* Code chrome never hover-reveals: the copy button is why the chrome exists. */}
          <CopyButton value={code} label="Copy code" size="xs" />
        </span>
      </div>
      {notice}
      {body !== undefined ? (
        body
      ) : (
        <pre
          // The code's inks pick their value by `color-scheme` (`light-dark()`);
          // an embed's host page may have the other one.
          style={{ colorScheme: mode }}
          className={cn(
            // `overscroll-x-contain`: a sideways flick at the end of a long line
            // does not hand the gesture to the page (a phone's back swipe).
            "ac-scroll-thin m-0 overflow-x-auto overscroll-x-contain px-4 pb-3.5 pt-0.5",
            "font-mono text-[length:var(--font-size-code,0.8125rem)] leading-[1.6]",
            "text-neutral-200",
            wrapped && "whitespace-pre-wrap [overflow-wrap:anywhere]"
          )}
        >
          <code className="block">
            {lines.map((line, index) => (
              // A line's position is stable as tokens and new lines are appended.
              // eslint-disable-next-line react/no-array-index-key
              <HighlightedLineView key={index} line={line} />
            ))}
          </code>
        </pre>
      )}
    </div>
  );
});

export default CodeBlock;
