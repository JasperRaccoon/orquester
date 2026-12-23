import React, { useEffect, useState } from "react";
import CodeMirror, { EditorView } from "@uiw/react-codemirror";
import { oneDark } from "@codemirror/theme-one-dark";
import { languages } from "@codemirror/language-data";
import { LanguageDescription, defaultHighlightStyle, syntaxHighlighting } from "@codemirror/language";
import type { Extension } from "@codemirror/state";
import { useAppStore } from "../../store/app";

export interface EditorProps {
  filename: string;
  value: string;
  readOnly?: boolean;
  /** 1-based line to scroll to + place the cursor on (e.g. a search-result jump). */
  jumpToLine?: number;
  /** 0-based char offset within the jump line to select the match from. */
  jumpToColumn?: number;
  /** Length (chars) of the match to select; 0/undefined places a bare cursor. */
  jumpLength?: number;
  /** Changes on every search-result open so re-clicking the same line re-jumps. */
  jumpNonce?: number;
  onChange: (value: string) => void;
  onSave?: () => void;
}

/** CodeMirror 6 editor with syntax highlighting (language inferred from name). */
export const Editor: React.FC<EditorProps> = ({ filename, value, readOnly, jumpToLine, jumpToColumn, jumpLength, jumpNonce, onChange, onSave }) => {
  const [langExtension, setLangExtension] = useState<Extension[]>([]);
  const [view, setView] = useState<EditorView | null>(null);
  // The editor is the one surface with its own colour system, so it follows the
  // resolved mode rather than the scheme: oneDark on dark, CodeMirror's default
  // light chrome + highlight style on light (a dark editor pane inside a light
  // app is the seam users notice first).
  const resolvedMode = useAppStore((s) => s.resolvedMode);
  const light = resolvedMode === "light";

  // Scroll to + select the requested line once the view exists and the document
  // has content. Keyed on (view, jumpToLine, jumpNonce, content-ready) so it fires
  // for the initial jump, for later jumps to a different line, AND for a repeat
  // click on the same line (jumpNonce changes), but not on every edit.
  const hasContent = value.length > 0;
  useEffect(() => {
    if (!view || jumpToLine == null || !hasContent) return;
    const doc = view.state.doc;
    if (doc.lines === 0) return;
    const clamped = Math.min(Math.max(1, Math.floor(jumpToLine)), doc.lines);
    const line = doc.line(clamped);
    // Column present (from a text-search hit): select the match and scroll it into
    // the center. Absent: fall back to a bare cursor at the line start.
    const col = jumpToColumn != null ? Math.min(Math.max(0, Math.floor(jumpToColumn)), line.length) : 0;
    const pos = line.from + col;
    const head = jumpLength != null ? Math.min(pos + Math.max(0, Math.floor(jumpLength)), line.to) : pos;
    view.dispatch({
      selection: { anchor: pos, head },
      effects: EditorView.scrollIntoView(pos, { y: "center" })
    });
  }, [view, jumpToLine, jumpToColumn, jumpLength, jumpNonce, hasContent]);

  useEffect(() => {
    let active = true;
    const description = LanguageDescription.matchFilename(languages, filename);
    if (!description) {
      setLangExtension([]);
      return;
    }
    description
      .load()
      .then((support) => {
        if (active) {
          setLangExtension([support]);
        }
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [filename]);

  return (
    <div
      // 16px under a finger: iOS zooms the page into any smaller editable text.
      className="h-full min-h-0 overflow-hidden text-[13px] coarse:text-base"
      onKeyDown={(e) => {
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
          e.preventDefault();
          onSave?.();
        }
      }}
    >
      <CodeMirror
        value={value}
        height="100%"
        style={{ height: "100%" }}
        theme={light ? "light" : oneDark}
        readOnly={readOnly}
        editable={!readOnly}
        // Soft-wrap long lines so text never runs off-screen (mobile or desktop);
        // the editor then only scrolls vertically. Matches the Git diff view.
        extensions={
          light
            ? [EditorView.lineWrapping, syntaxHighlighting(defaultHighlightStyle), ...langExtension]
            : [EditorView.lineWrapping, ...langExtension]
        }
        onChange={onChange}
        onCreateEditor={(v) => setView(v)}
        basicSetup={{ highlightActiveLine: !readOnly, foldGutter: true }}
      />
    </div>
  );
};
