/**
 * Escape a string for literal use inside `new RegExp(...)`.
 *
 * The output is safe only outside a character class (`-` is deliberately not
 * escaped). The set it escapes is exactly ECMAScript's SyntaxCharacter set,
 * which is what keeps the output legal under the `u` flag (`row-chrome.ts`
 * uses `"gu"`; adding `-` would make it throw "Invalid escape" for a
 * hyphenated skill).
 */
export function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}
