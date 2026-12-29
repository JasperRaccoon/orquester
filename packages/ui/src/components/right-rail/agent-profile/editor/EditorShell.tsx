/**
 * The inside of every agent-profile editor: a header (title, the agent, and
 * Cancel), an optional toolbar that never scrolls away (the skill source
 * switcher), a body that scrolls, and the Save bar with whatever the last save
 * said above it. The header draws its line only over scrolled content. On a phone the header and the bar are the sheet's sticky
 * ends and the body scrolls between them; on desktop the same inside the
 * dialog. Measures its own width for the forms below (`EditorWideContext`).
 */

import React, { useState } from "react";
import { Loader2 } from "lucide-react";

import { useElementWidth } from "../../../../hooks/use-element-width";
import { cn } from "../../../../lib/cn";
import { Kbd } from "../../../agent-chat/primitives/Kbd";
import { Button } from "../../../ui/button";
import { ModalCloseButton } from "../../../ui/modal";
import { EditorWideContext, useEditorEnv } from "./env";
import { agentLabel, assumedWidth, isWide } from "./layout.logic";

interface EditorPrimaryAction {
  label: string;
  /** While the request is in flight: a spinner and this label ("Saving…"). */
  busyLabel?: string;
  busy?: boolean;
  disabled?: boolean;
  /** Why it is disabled (the tooltip). */
  title?: string;
  onClick: () => void;
  tone?: "default" | "danger";
}

/** Ctrl/Cmd+Enter, the editors' Save — not an IME's Enter, not a held repeat. */
function isSaveChord(event: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "repeat" | "isComposing">): boolean {
  return event.key === "Enter" && (event.metaKey || event.ctrlKey) && !event.repeat && !event.isComposing;
}

interface EditorShellProps {
  title: string;
  /** Under the title; defaults to the agent's name. */
  subtitle?: string;
  toolbar?: React.ReactNode;
  /** Between the body and the buttons: the error banner, a conflict prompt, the upload's progress. */
  status?: React.ReactNode;
  /** `null` for a view with nothing to save (a plugin's details). */
  primary: EditorPrimaryAction | null;
  /** What the primary action will do, beside it: "Adds 2 skills and 1 MCP server". */
  summary?: React.ReactNode;
  /** Extra buttons left of the primary one ("Back"). */
  secondary?: React.ReactNode;
  /** The body lays its children out in a column that fills a tall editor (CodeMirror takes what is left). */
  fill?: boolean;
  /** Cancel's label: "Close" for a view with nothing to lose. */
  cancelLabel?: string;
  children: React.ReactNode;
}

export const EditorShell: React.FC<EditorShellProps> = ({
  title,
  subtitle,
  toolbar,
  status,
  primary,
  summary,
  secondary,
  fill = false,
  cancelLabel = "Cancel",
  children
}) => {
  const env = useEditorEnv();
  const phone = env.variant === "phone";
  const [rootRef, measured] = useElementWidth<HTMLDivElement>();
  // 0 is an editor that is not laid out, no more a measurement than null.
  const width = measured || assumedWidth(env.variant);
  const [scrolled, setScrolled] = useState(false);
  const sub = subtitle ?? agentLabel(env.agent);
  const canSubmit = primary !== null && !primary.disabled && !primary.busy && env.connected;

  return (
    <div
      ref={rootRef}
      data-editor-variant={env.variant}
      className={cn(
        "flex min-h-0 w-full min-w-0 flex-col",
        // A phone's sheet is a column: take all of it. A desktop dialog grows
        // to its content, or to this height for an editor that fills.
        phone ? "flex-1" : fill && "h-[min(88dvh,860px)]"
      )}
      // Capture, so the chord saves from inside CodeMirror too: its own keymap
      // binds Mod-Enter (insert a blank line) and would take the key first.
      onKeyDownCapture={(event) => {
        if (!isSaveChord(event.nativeEvent)) return;
        event.preventDefault();
        event.stopPropagation();
        if (canSubmit) primary.onClick();
      }}
    >
      <header
        className={cn(
          "flex shrink-0 items-center gap-3 border-b transition-colors duration-150",
          scrolled && !toolbar ? "border-neutral-800" : "border-transparent",
          phone ? "min-h-14 px-4 py-1.5 short:min-h-11 short:py-1" : "px-5 pb-2 pt-4 short:pt-3"
        )}
      >
        <div className="min-w-0 flex-1">
          <h2 title={title} className="truncate text-read font-semibold text-neutral-50">
            {title}
          </h2>
          {sub ? (
            <p title={sub} className="truncate text-xs text-neutral-400">
              {sub}
            </p>
          ) : null}
        </div>
        {phone ? (
          <Button type="button" variant="ghost" onClick={env.requestClose} className="-mr-2 h-10 px-3 text-read">
            {cancelLabel}
          </Button>
        ) : (
          <span className="shrink-0 self-start">
            <ModalCloseButton onClose={env.requestClose} />
          </span>
        )}
      </header>

      {/* The toolbar reads the width too: the source switcher's short labels on a phone. */}
      <EditorWideContext.Provider value={isWide(width)}>
        {toolbar ? (
          <div
            className={cn(
              "shrink-0 border-b pb-3 pt-1 transition-colors duration-150 short:pb-1.5",
              scrolled ? "border-neutral-800" : "border-transparent",
              phone ? "px-4" : "px-5"
            )}
          >
            {toolbar}
          </div>
        ) : null}

        <div
          onScroll={(event) => {
            // The body's own scroll only: CodeMirror's bubbles through React too.
            if (event.target === event.currentTarget) setScrolled(event.currentTarget.scrollTop > 2);
          }}
          className={cn(
            "min-h-0 min-w-0 flex-1 overflow-y-auto overscroll-contain pb-5 pt-2 short:pb-3",
            phone ? "px-4" : "px-5",
            fill ? "flex flex-col gap-5" : "space-y-5"
          )}
        >
          {children}
        </div>
      </EditorWideContext.Provider>

      <footer
        className={cn(
          "shrink-0 border-t border-neutral-800",
          phone ? "px-4 py-2.5 short:py-1.5" : "px-5 py-3 short:py-2"
        )}
      >
        {status ? <div className="mb-3 min-w-0 space-y-2 empty:hidden">{status}</div> : null}
        {phone && summary ? <p className="mb-2 text-center text-xs text-neutral-400">{summary}</p> : null}
        <div className="flex items-center justify-end gap-2">
          {phone || primary === null ? null : summary ? (
            <p className="mr-auto min-w-0 text-xs leading-4 text-neutral-400 [overflow-wrap:anywhere]">{summary}</p>
          ) : (
            <span className="mr-auto inline-flex items-center gap-1.5 text-micro text-neutral-500 coarse:hidden">
              <Kbd combo="mod+enter" /> {primary.label === "Save" ? "to save" : "to confirm"}
            </span>
          )}
          {secondary}
          {!phone ? (
            <Button type="button" variant={primary === null ? "secondary" : "ghost"} onClick={env.requestClose}>
              {cancelLabel}
            </Button>
          ) : null}
          {primary !== null ? (
            <Button
              type="button"
              variant={primary.tone === "danger" ? "danger" : "default"}
              disabled={!canSubmit}
              title={!env.connected ? "Not connected to the daemon" : primary.title}
              onClick={primary.onClick}
              className={cn(phone ? "h-11 min-w-0 flex-1 text-read short:h-10" : "max-w-[18rem]", primary.busy && "disabled:opacity-80")}
            >
              {primary.busy ? (
                <>
                  <Loader2 size={14} aria-hidden className="animate-spin motion-reduce:animate-none" />
                  {primary.busyLabel ?? "Saving…"}
                </>
              ) : (
                <span className="min-w-0 truncate">{primary.label}</span>
              )}
            </Button>
          ) : phone ? (
            <Button type="button" variant="secondary" onClick={env.requestClose} className="h-11 flex-1 text-read short:h-10">
              {cancelLabel}
            </Button>
          ) : null}
        </div>
      </footer>
    </div>
  );
};
