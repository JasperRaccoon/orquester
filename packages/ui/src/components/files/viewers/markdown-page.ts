import { renderMarkdownDocument } from "../../../lib/markdown-preview";
import { highlightCode } from "../../agent-chat/timeline/markdown/highlight-core";
import { loadLanguageParser } from "../../agent-chat/timeline/markdown/languages";
import { inkOf } from "../code-ink";

/**
 * The theme's variables the page uses. It lives in a sandboxed iframe with an
 * origin of its own: nothing is inherited, so their current values travel with it
 * (its fonts cannot, so the text falls back to the system's).
 */
const THEME_VARS = [
  ...[50, 100, 200, 300, 400, 500, 700, 800, 900, 950].map((step) => `--n-${step}`),
  "--accent",
  "--accent-solid",
  "--sem-danger-400"
];

/** Over the document's own stylesheet: the scheme's colours, a reading measure and a calmer hierarchy. */
const PAGE_CSS = `
  body { margin: 0 auto; max-width: 47rem; padding: 32px 32px 30vh; background: rgb(var(--n-950)); color: rgb(var(--n-200));
    font: 15px/1.65 ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; overflow-wrap: anywhere; }
  ::selection { background: rgb(var(--accent-solid) / 0.35); }
  h1, h2, h3, h4, h5, h6 { margin: 1.9em 0 0.55em; padding: 0; border: 0; line-height: 1.3; font-weight: 600; letter-spacing: -0.012em;
    color: rgb(var(--n-50)); text-wrap: balance; scroll-margin-top: 16px; }
  h1 { font-size: 1.73em; letter-spacing: -0.022em; }
  h2 { font-size: 1.3em; }
  h3 { font-size: 1.1em; }
  h4, h5, h6 { font-size: 1em; color: rgb(var(--n-100)); }
  p, ul, ol, blockquote, table, pre { margin: 0 0 1.05em; }
  a { color: rgb(var(--accent)); text-decoration: underline; text-decoration-color: rgb(var(--accent) / 0.4); text-underline-offset: 3px; }
  a:hover { text-decoration-color: currentColor; }
  strong { font-weight: 600; color: rgb(var(--n-50)); }
  code { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 0.87em; padding: 0.15em 0.4em; border-radius: 5px;
    background: rgb(var(--n-800)); color: rgb(var(--n-100)); }
  pre { padding: 14px 16px; border-radius: 10px; background: rgb(var(--n-900)); line-height: 1.6; }
  pre code { padding: 0; background: none; font-size: 13px; overflow-wrap: normal; }
  blockquote { padding: 0 0 0 1.1em; border-left: 2px solid rgb(var(--n-700)); color: rgb(var(--n-300)); }
  ul, ol { padding-left: 1.5em; }
  li + li { margin-top: 0.3em; }
  li::marker { color: rgb(var(--n-500)); font-variant-numeric: tabular-nums; }
  li:has(> input[type="checkbox"]), li:has(> p > input[type="checkbox"]) { list-style: none; }
  li > input[type="checkbox"] { width: 14px; height: 14px; margin: 0 0.5em 0 -1.45em; vertical-align: -2px; accent-color: rgb(var(--n-500)); }
  hr { border-top: 1px solid rgb(var(--n-800)); margin: 2.4em 0; }
  table { font-size: 0.93em; font-variant-numeric: tabular-nums; }
  th, td { border: 0; border-bottom: 1px solid rgb(var(--n-800)); padding: 7px 20px 7px 0; text-align: left; vertical-align: top; }
  th { background: none; font-weight: 500; color: rgb(var(--n-400)); }
  img { height: auto; border-radius: 8px; }
  @media (max-width: 560px) { body { padding: 20px 18px 30vh; } }
`;

const ENTITIES: Record<string, string> = { "&lt;": "<", "&gt;": ">", "&quot;": '"', "&#39;": "'", "&amp;": "&" };
const decode = (html: string) => html.replace(/&(?:lt|gt|quot|#39|amp);/g, (entity) => ENTITIES[entity]!);
const encode = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;");

/** Fenced code in the editor's own colours; a fence in an unknown language stays plain. */
async function withCodeColours(html: string): Promise<string> {
  const fence = /(<pre><code class="language-([^"\s]+)">)([\s\S]*?)(<\/code><\/pre>)/g;
  const blocks = await Promise.all(
    [...html.matchAll(fence)].map(async ([, open, language, body, close]) => {
      const parser = await loadLanguageParser(language);
      const lines = highlightCode(decode(body!), parser);
      const code = lines
        .map((line) =>
          line
            .map(({ text }, index) => {
              const ink = inkOf(line, index);
              return ink ? `<span style="color:${ink}">${encode(text)}</span>` : encode(text);
            })
            .join("")
        )
        .join("\n");
      return `${open}${code}${close}`;
    })
  );
  let index = 0;
  return html.replace(fence, () => blocks[index++]!);
}

/** A Markdown file as a page of the app: its text, coloured by the scheme `root` shows. */
export async function markdownPage(markdown: string, title: string, mode: "light" | "dark", root: Element): Promise<string> {
  const page = await withCodeColours(renderMarkdownDocument(markdown, title, mode));
  const theme = getComputedStyle(root);
  const vars = THEME_VARS.map((name) => `${name}: ${theme.getPropertyValue(name).trim()};`).join(" ");
  return page.replace("</head>", () => `<style>:root { color-scheme: ${theme.colorScheme}; ${vars} }${PAGE_CSS}</style></head>`);
}
