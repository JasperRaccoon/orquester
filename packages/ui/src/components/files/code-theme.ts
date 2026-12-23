import { EditorView } from "@uiw/react-codemirror";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { tags as t } from "@lezer/highlight";
import type { Extension } from "@codemirror/state";
import { CODE_INK as ink } from "./code-ink";

const n = (step: number, alpha?: number) => `rgb(var(--n-${step})${alpha === undefined ? "" : ` / ${alpha}`})`;
const accent = "rgb(var(--accent))";
const wash = (alpha: number) => `rgb(var(--accent-solid) / ${alpha})`;

/** The editor on the pane it sits in: no surface of its own, the scheme's neutrals, the accent for the caret and what is selected. */
const surface = {
  "&": { color: n(200), backgroundColor: "transparent" },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "1.65", overscrollBehavior: "contain" },
  ".cm-content": { padding: "10px 0 30vh", caretColor: accent },
  ".cm-line": { padding: "0 20px 0 6px" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: accent, borderLeftWidth: "2px", marginLeft: "-1px" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
    backgroundColor: wash(0.32)
  },
  ".cm-gutters": { backgroundColor: n(950), color: n(500, 0.85), border: "none", paddingLeft: "6px" },
  ".cm-lineNumbers .cm-gutterElement": { padding: "0 6px 0 8px", minWidth: "32px", fontVariantNumeric: "tabular-nums" },
  ".cm-foldGutter .cm-gutterElement": { width: "14px", padding: "0", color: n(500), transition: "opacity 150ms", cursor: "pointer" },
  ".cm-foldGutter .cm-gutterElement:hover": { color: n(100) },
  "@media (hover: hover)": {
    ".cm-foldGutter .cm-gutterElement": { opacity: "0" },
    ".cm-gutters:hover .cm-foldGutter .cm-gutterElement, .cm-foldGutter .cm-gutterElement:has([title='Unfold line'])": { opacity: "1" }
  },
  ".cm-activeLine": { backgroundColor: n(800, 0.4) },
  ".cm-activeLineGutter": { backgroundColor: "transparent", color: n(200) },
  ".cm-foldPlaceholder": {
    backgroundColor: n(800),
    border: "none",
    borderRadius: "5px",
    color: n(300),
    margin: "0 4px",
    padding: "0 6px"
  },
  "&.cm-focused .cm-matchingBracket, &.cm-focused .cm-nonmatchingBracket": { backgroundColor: n(700, 0.7), outline: "none" },
  "&.cm-focused .cm-nonmatchingBracket": { color: "rgb(var(--sem-danger-400))" },
  ".cm-selectionMatch": { backgroundColor: n(700, 0.55) },
  ".cm-searchMatch": { backgroundColor: wash(0.28), borderRadius: "3px", outline: "none" },
  ".cm-searchMatch.cm-searchMatch-selected": { backgroundColor: wash(0.6) },

  // Ctrl+F and its panel, the completion list: the app's own controls.
  ".cm-panels": { backgroundColor: n(900), color: n(200), fontFamily: "var(--font-sans)" },
  ".cm-panels.cm-panels-top": { borderBottom: `1px solid ${n(800)}` },
  ".cm-panels.cm-panels-bottom": { borderTop: `1px solid ${n(800)}` },
  ".cm-panel.cm-search": { display: "flex", flexWrap: "wrap", alignItems: "center", gap: "6px", padding: "8px 40px 8px 10px" },
  ".cm-panel.cm-search br": { flexBasis: "100%", height: "0", content: "''" },
  ".cm-panel.cm-search label": { display: "inline-flex", alignItems: "center", gap: "4px", margin: "0 4px 0 0", fontSize: "12px", color: n(400) },
  ".cm-textfield": {
    margin: "0",
    height: "28px",
    padding: "0 8px",
    fontSize: "13px",
    color: n(100),
    backgroundColor: n(950),
    border: `1px solid ${n(700)}`,
    borderRadius: "8px"
  },
  ".cm-textfield:focus": { outline: "none", borderColor: accent },
  ".cm-button": {
    margin: "0",
    height: "28px",
    padding: "0 10px",
    fontSize: "12px",
    fontWeight: "500",
    color: n(100),
    backgroundColor: n(800),
    backgroundImage: "none",
    border: "none",
    borderRadius: "8px",
    textTransform: "capitalize"
  },
  ".cm-button:hover": { backgroundColor: n(700) },
  ".cm-button:active": { backgroundImage: "none", backgroundColor: n(700) },
  ".cm-panel.cm-search [name=close]": { top: "8px", right: "10px", width: "28px", height: "28px", fontSize: "18px", color: n(400) },
  ".cm-tooltip": {
    backgroundColor: n(900),
    color: n(200),
    border: `1px solid ${n(800)}`,
    borderRadius: "10px",
    overflow: "hidden",
    boxShadow: "0 10px 24px -6px rgb(var(--shadow-rgb) / var(--shadow-far))"
  },
  ".cm-tooltip.cm-tooltip-autocomplete > ul": { fontFamily: "var(--font-mono)", padding: "4px" },
  ".cm-tooltip.cm-tooltip-autocomplete > ul > li": { padding: "3px 8px", borderRadius: "6px" },
  ".cm-tooltip.cm-tooltip-autocomplete > ul > li[aria-selected]": { backgroundColor: n(800), color: n(50) }
};

const syntax = HighlightStyle.define([
  { tag: [t.comment, t.meta, t.processingInstruction], color: ink.comment },
  { tag: [t.keyword, t.modifier, t.operatorKeyword, t.controlKeyword, t.moduleKeyword, t.definitionKeyword, t.self], color: ink.keyword },
  { tag: [t.string, t.special(t.string), t.character, t.attributeValue], color: ink.string },
  { tag: [t.regexp, t.escape], color: ink.escape },
  { tag: [t.number, t.bool, t.null, t.atom, t.unit, t.color], color: ink.number },
  { tag: [t.typeName, t.className, t.namespace, t.annotation], color: ink.type },
  { tag: [t.function(t.variableName), t.function(t.propertyName), t.macroName], color: ink.name },
  { tag: [t.definition(t.variableName), t.definition(t.propertyName), t.heading], color: ink.definition },
  { tag: [t.propertyName, t.variableName, t.labelName], color: ink.property },
  { tag: t.attributeName, color: ink.type },
  { tag: t.tagName, color: ink.tag },
  { tag: [t.operator, t.punctuation, t.separator, t.bracket], color: ink.punctuation },
  { tag: [t.link, t.url], color: ink.link },
  { tag: [t.heading, t.strong], fontWeight: "600" },
  { tag: t.emphasis, fontStyle: "italic" },
  { tag: t.strikethrough, textDecoration: "line-through" },
  { tag: t.invalid, color: "rgb(var(--sem-danger-400))" }
]);

const themeFor = (dark: boolean): Extension => [EditorView.theme(surface, { dark }), syntaxHighlighting(syntax)];
/** CodeMirror still wants to know the mode for its own defaults; every colour above follows the page by itself. */
export const editorThemes = { dark: themeFor(true), light: themeFor(false) };
