/**
 * A text field that takes workflow templates: CodeMirror
 * with `{{ … }}` expressions, `{variables}` and `secrets.*` set as chips, and
 * autocompletion of what the block can read at the caret — upstream blocks'
 * outputs, the trigger, the run, the project, secrets, filters, and (in an
 * agent prompt) the saved-prompt variables.
 *
 * Painted with the theme's own variables (not oneDark), so it matches the
 * inspector in every scheme and mode. The completion source is the pure
 * `templateCompletions`, handed to the basic setup's `autocompletion()` as
 * language data — no direct `@codemirror/autocomplete` import. Single-line
 * fields take no line breaks.
 *
 * Inside a `Field` its editable content takes the Field's id, label
 * (`aria-labelledby`) and message ids (`useFieldControl`); inside a read-only
 * form (`useReadOnly`) it can't be edited. Its ref's `insertData()` types `{{  }}` at the caret
 * as the user would, which opens the completion list — so "what can I put
 * here" needs no knowledge of the `{{` trigger.
 */

import React, { useImperativeHandle, useMemo, useRef } from "react";
import CodeMirror, {
  Decoration,
  EditorState,
  EditorView,
  MatchDecorator,
  ViewPlugin,
  placeholder as placeholderExtension,
  type DecorationSet,
  type ViewUpdate
} from "@uiw/react-codemirror";

import { isPromptVariableName } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { splitGuideText } from "../../../lib/workflows/guide-text";
import { templateCompletions, type CompletionScope } from "../../../lib/workflows/inspector-autocomplete";
import { useFieldControl, useReadOnly } from "../ui/controls";

export interface TemplateEditorProps {
  value: string;
  onChange: (value: string) => void;
  scope: CompletionScope;
  multiline?: boolean;
  /** Multi-line: the editor's minimum / maximum height in px. */
  minHeight?: number;
  maxHeight?: number;
  placeholder?: string;
  ariaLabel: string;
  invalid?: boolean;
  monospace?: boolean;
  className?: string;
  onBlur?: () => void;
  autoFocus?: boolean;
  /** The editable content's id; defaults to the enclosing Field's (its label points here). */
  id?: string;
}

/** What a TemplateEditor's ref can do. */
export interface TemplateEditorHandle {
  /** Type `{{  }}` at the caret (replacing a selection) and open the completion list inside it. */
  insertData: () => void;
  focus: () => void;
}

/**
 * The value a template puts in, set as one chip in the text: what it names in
 * the chip's ink, its braces dimmed. A secret is tinted (whoever reads the
 * filled-in text sees its value), and a name the block can't read is marked
 * once validation has refused the field.
 */
const CHIP = "bg-neutral-700/60 py-px font-mono text-[0.92em]";
const BRACE = "text-neutral-500";
const TOKEN_TEXT = {
  data: "text-neutral-50",
  secret: "text-warn",
  unknown: "text-danger underline decoration-wavy decoration-1 underline-offset-[3px]"
} as const;
type TokenKind = keyof typeof TOKEN_TEXT;

const OPEN_BRACE = Decoration.mark({ class: `${CHIP} ${BRACE} rounded-l pl-0.5` });
const CLOSE_BRACE = Decoration.mark({ class: `${CHIP} ${BRACE} rounded-r pr-0.5` });
const TOKEN_MARK = {
  data: Decoration.mark({ class: `${CHIP} ${TOKEN_TEXT.data}` }),
  secret: Decoration.mark({ class: `${CHIP} ${TOKEN_TEXT.secret}` }),
  unknown: Decoration.mark({ class: `${CHIP} ${TOKEN_TEXT.unknown}` })
} as const;

/** A `{variable}` outside the editor (a saved prompt's preview), set the way the editor sets it. */
export const PromptVariable: React.FC<{ name: string }> = ({ name }) => (
  <span className={cn(CHIP, TOKEN_TEXT.data, "box-decoration-clone rounded px-0.5")}>
    <span className={BRACE}>{"{"}</span>
    {name}
    <span className={BRACE}>{"}"}</span>
  </span>
);

/** `known`: the readable blocks' names, given only for a field that validation refused. */
function tokenDecorator(promptVariables: boolean, known: ReadonlySet<string> | null): MatchDecorator {
  const kindOf = (expression: string): TokenKind => {
    if (/^\s*secrets\./.test(expression)) return "secret";
    const node = /^\s*nodes\.([A-Za-z][A-Za-z0-9_]*)/.exec(expression)?.[1];
    return node !== undefined && known !== null && !known.has(node) ? "unknown" : "data";
  };
  return new MatchDecorator({
    regexp: /\{\{[^\n]*?\}\}|\{[A-Za-z][A-Za-z0-9]*\}/g,
    decorate: (add, from, to, match, view) => {
      const text = match[0];
      const before = from > 0 ? view.state.doc.sliceString(from - 1, from) : "";
      const brace = text.startsWith("{{") ? 2 : 1;
      const inner = text.slice(brace, -brace);
      if (brace === 2) {
        if (before === "\\") return;
      } else if (!promptVariables || !isPromptVariableName(inner) || before === "{") {
        // `{{name}}` is an escape; the single-brace match inside it is not a variable.
        return;
      }
      add(from, from + brace, OPEN_BRACE);
      if (inner.length > 0) add(from + brace, to - brace, TOKEN_MARK[brace === 2 ? kindOf(inner) : "data"]);
      add(to - brace, to, CLOSE_BRACE);
    }
  });
}

function tokenPlugin(promptVariables: boolean, known: ReadonlySet<string> | null) {
  const decorator = tokenDecorator(promptVariables, known);
  return ViewPlugin.fromClass(
    class {
      decorations: DecorationSet;
      constructor(view: EditorView) {
        this.decorations = decorator.createDeco(view);
      }
      update(update: ViewUpdate): void {
        this.decorations = decorator.updateDeco(update, this.decorations);
      }
    },
    { decorations: (plugin) => plugin.decorations }
  );
}

/** A completion's info panel: the shared guide's text, its `backtick` spans as code. */
function completionInfo(text: string): () => Node {
  return () => {
    const root = document.createElement("div");
    for (const span of splitGuideText(text)) {
      if (span.code) {
        const code = document.createElement("code");
        code.textContent = span.text;
        root.appendChild(code);
      } else root.appendChild(document.createTextNode(span.text));
    }
    return root;
  };
}

/** The slice of CodeMirror's CompletionContext the source reads. */
interface CompletionContextLike {
  state: EditorState;
  pos: number;
}

const THEME = EditorView.theme({
  "&": {
    backgroundColor: "transparent",
    color: "rgb(var(--n-100))",
    fontSize: "13px"
  },
  "&.cm-focused": { outline: "none" },
  ".cm-content": { padding: "5px 0", caretColor: "rgb(var(--n-50))", fontFamily: "inherit" },
  ".cm-line": { padding: "0 10px", lineHeight: "20px" },
  ".cm-cursor": { borderLeftColor: "rgb(var(--n-50))" },
  "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection": {
    backgroundColor: "rgb(var(--n-600) / 0.45) !important"
  },
  ".cm-placeholder": { color: "rgb(var(--n-500))" },
  ".cm-scroller": { fontFamily: "inherit", overflowX: "hidden" },
  ".cm-tooltip": {
    backgroundColor: "rgb(var(--n-900))",
    border: "1px solid rgb(var(--n-800))",
    borderRadius: "10px",
    boxShadow: "0 2px 4px rgb(var(--shadow-rgb) / var(--shadow-near)), 0 10px 24px -6px rgb(var(--shadow-rgb) / var(--shadow-far))",
    overflow: "hidden"
  },
  ".cm-tooltip-autocomplete > ul": { fontFamily: "inherit", maxHeight: "16em", padding: "4px" },
  ".cm-tooltip-autocomplete > ul > li": {
    padding: "3px 8px",
    borderRadius: "6px",
    color: "rgb(var(--n-200))",
    lineHeight: "20px"
  },
  ".cm-tooltip-autocomplete > ul > li[aria-selected]": {
    backgroundColor: "rgb(var(--n-800))",
    color: "rgb(var(--n-50))"
  },
  ".cm-completionDetail": { color: "rgb(var(--n-500))", fontStyle: "normal", marginLeft: "8px", fontSize: "11px" },
  ".cm-completionMatchedText": { textDecoration: "none", color: "rgb(var(--n-50))", fontWeight: "600" },
  ".cm-completionIcon": { opacity: "0.6", width: "1.1em" },
  ".cm-tooltip.cm-completionInfo": {
    maxWidth: "280px",
    padding: "8px 10px",
    fontSize: "12px",
    lineHeight: "18px",
    color: "rgb(var(--n-300))"
  },
  ".cm-completionInfo code": {
    fontFamily: "var(--font-mono)",
    fontSize: "11px",
    color: "rgb(var(--n-100))"
  }
});

const MONO = EditorView.theme({
  ".cm-content, .cm-scroller": {
    fontFamily: "var(--font-mono)",
    fontSize: "12px"
  }
});

const withoutLineBreaks = (text: string): string => text.replace(/[\r\n]+/g, "");

/** No line break gets in, as in a text input: Enter does nothing, and pasted or dropped text loses its own. */
const SINGLE_LINE = [
  EditorState.transactionFilter.of((tr) => (tr.newDoc.lines > 1 ? [] : tr)),
  EditorView.clipboardInputFilter.of(withoutLineBreaks),
  // Not CodeMirror's own paste: a line copied whole from another editor it puts in as a line of its own.
  EditorView.domEventHandlers({
    paste: (event, view) => {
      const text = withoutLineBreaks(event.clipboardData?.getData("text/plain") ?? "");
      if (text === "" || view.state.readOnly) return false;
      view.dispatch(view.state.replaceSelection(text), { userEvent: "input.paste", scrollIntoView: true });
      return true;
    }
  })
];

export const TemplateEditor = React.forwardRef<TemplateEditorHandle, TemplateEditorProps>(function TemplateEditor({
  value,
  onChange,
  scope,
  multiline = false,
  minHeight = 96,
  maxHeight = 360,
  placeholder,
  ariaLabel,
  invalid,
  monospace,
  className,
  onBlur,
  autoFocus,
  id
}, ref) {
  const scopeRef = useRef(scope);
  scopeRef.current = scope;
  const viewRef = useRef<EditorView | null>(null);
  const control = useFieldControl(id);
  // Inside a read-only form: a disabled fieldset doesn't reach a contenteditable, so say it here.
  const readOnly = useReadOnly();

  useImperativeHandle(
    ref,
    () => ({
      insertData: () => {
        const view = viewRef.current;
        if (!view || readOnly) return;
        view.focus();
        const { from, to } = view.state.selection.main;
        // "input.type" is what makes CodeMirror's completion start, as if typed.
        view.dispatch({ changes: { from, to, insert: "{{  }}" }, selection: { anchor: from + 3 }, userEvent: "input.type", scrollIntoView: true });
      },
      focus: () => viewRef.current?.focus()
    }),
    [readOnly]
  );

  // Which names it can read, as one value: only a refused field marks the others.
  const known = invalid ? scope.upstream.map((node) => node.name).join(" ") : null;

  const extensions = useMemo(() => {
    const source = (context: CompletionContextLike) => {
      const answer = templateCompletions(context.state.doc.toString(), context.pos, scopeRef.current);
      if (answer === null) return null;
      return {
        from: answer.from,
        to: answer.to,
        options: answer.options.map((option) => ({
          label: option.label,
          type: option.type,
          ...(option.apply !== undefined ? { apply: option.apply } : {}),
          ...(option.detail !== undefined ? { detail: option.detail } : {}),
          ...(option.info !== undefined ? { info: completionInfo(option.info) } : {})
        })),
        validFor: /^[A-Za-z0-9_]*$/
      };
    };
    return [
      THEME,
      ...(monospace ? [MONO] : []),
      ...(multiline ? [EditorView.lineWrapping] : SINGLE_LINE),
      ...(readOnly ? [EditorState.readOnly.of(true), EditorView.editable.of(false)] : []),
      tokenPlugin(scope.promptVariables, known === null ? null : new Set(known.split(" "))),
      EditorState.languageData.of(() => [{ autocomplete: source }]),
      EditorView.contentAttributes.of({
        // Inside a Field its visible label names the editor; `ariaLabel` otherwise.
        ...(control.labelledBy ? { "aria-labelledby": control.labelledBy } : { "aria-label": ariaLabel }),
        ...(control.id ? { id: control.id } : {}),
        ...(control.describedBy ? { "aria-describedby": control.describedBy } : {}),
        ...(invalid ? { "aria-invalid": "true" } : {})
      }),
      ...(placeholder ? [placeholderExtension(placeholder)] : [])
    ];
    // The scope rides a ref: a new upstream list must not rebuild the editor.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [multiline, monospace, scope.promptVariables, ariaLabel, placeholder, control.id, control.describedBy, control.labelledBy, invalid, known, readOnly]);

  return (
    <div
      className={cn(
        // The look of `ui/input`, so a field that takes data is one more field.
        "wf-cm min-w-0 rounded-md border bg-neutral-900/60 transition-[border-color,box-shadow] duration-150 focus-within:ring-[3px]",
        invalid
          ? "border-danger-500/70 focus-within:border-danger focus-within:ring-danger-500/25"
          : "border-neutral-700/80 can-hover:hover:border-neutral-600 focus-within:border-accent focus-within:ring-accent-solid/25",
        // 16 px under a finger, on the element that takes the focus: iOS zooms the page into anything smaller.
        "[.wf-touch_&]:[&_.cm-content]:!py-[7px] [.wf-touch_&]:[&_.cm-content]:!text-base",
        readOnly && "opacity-70",
        className
      )}
      onKeyDown={(event) => {
        // Keep the editor's own keys (Escape closes its completion list) out of the canvas shortcuts.
        event.stopPropagation();
      }}
    >
      <CodeMirror
        value={value}
        onChange={onChange}
        onBlur={onBlur}
        autoFocus={autoFocus}
        onCreateEditor={(view) => {
          viewRef.current = view;
        }}
        theme="none"
        extensions={extensions}
        minHeight={multiline ? `${minHeight}px` : undefined}
        maxHeight={multiline ? `${maxHeight}px` : undefined}
        basicSetup={{
          lineNumbers: false,
          foldGutter: false,
          highlightActiveLine: false,
          highlightActiveLineGutter: false,
          highlightSelectionMatches: false,
          bracketMatching: false,
          closeBrackets: false,
          autocompletion: true,
          completionKeymap: true,
          searchKeymap: false,
          lintKeymap: false,
          foldKeymap: false,
          indentOnInput: false,
          crosshairCursor: false,
          rectangularSelection: false,
          dropCursor: false
        }}
      />
    </div>
  );
});
