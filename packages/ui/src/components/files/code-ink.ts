import type { HighlightedLine, TokenClass } from "../agent-chat/timeline/markdown/highlight-core";

const both = (light: string, dark: string) => `light-dark(rgb(${light}), rgb(${dark}))`;

/**
 * The colours of code: the editor and the diffs. Names, properties and
 * punctuation stay on the scheme's own neutrals; five soft hues, equal in
 * weight, mark what a reader scans for. `light-dark()` reads the page's
 * `color-scheme`, so nothing here branches on the mode (an engine without it
 * drops the colour and shows plain ink). Every one clears 4.5:1 on the pane and
 * on a diff's bands.
 */
const keyword = both("126 48 170", "206 162 240");
const string = both("28 104 62", "156 208 162");
const number = both("146 78 12", "230 184 130");
const type = both("10 104 116", "126 206 208");
const name = both("44 82 186", "152 184 250");

export const CODE_INK = {
  keyword,
  control: keyword,
  string,
  regexp: string,
  escape: number,
  number,
  type,
  name,
  definition: "rgb(var(--n-50))",
  property: "rgb(var(--n-200))",
  comment: "rgb(var(--n-500))",
  meta: "rgb(var(--n-500))",
  operator: "rgb(var(--n-400))",
  punctuation: "rgb(var(--n-400))",
  bracket: "rgb(var(--n-400))",
  heading: "rgb(var(--n-50))",
  link: "rgb(var(--accent))",
  emphasis: "rgb(var(--n-100))",
  strong: "rgb(var(--n-50))",
  invalid: "rgb(var(--sem-danger-400))",
  tag: both("170 40 78", "240 156 172")
} satisfies Record<TokenClass, string> & { tag: string };

/**
 * A run's colour in its line. The grammar calls every name a name; only the
 * ones being called take the hue, as in the editor, and the rest stay ink.
 */
export function inkOf(line: HighlightedLine, index: number): string | undefined {
  const { cls } = line[index]!;
  if (cls === null) return undefined;
  if (cls === "name" && !/^\s*\(/.test(line[index + 1]?.text ?? "")) return "rgb(var(--n-100))";
  return CODE_INK[cls];
}
