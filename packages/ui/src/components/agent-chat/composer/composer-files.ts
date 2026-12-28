/**
 * File paths in the prompt. A non-image attachment's absolute daemon-side path
 * (`AttachmentRef.path`) is inserted at the caret when its upload completes —
 * it is not known before — and leaves with its chip. Images use `[Image #N]`
 * (`composer-images.ts`). The host lists any path the text does not name in an
 * `Attached files:` block.
 */

import { escapeRegExp } from "../../../lib/regexp";

/**
 * Remove ONE occurrence of `path` and the single space beside it, so
 * "see /t/a.xlsx now" reads "see now" and "/t/a.xlsx then" reads "then".
 */
export function removeFilePath(text: string, path: string): string {
  if (path.length === 0 || !text.includes(path)) return text;
  const escaped = escapeRegExp(path);
  return text.replace(
    new RegExp(`^${escaped}\\s?|\\s?${escaped}(?=\\s|$)|${escaped}`),
    ""
  );
}

/** True when the draft already names the path (a returned queued message, a reload). */
export function textNamesPath(text: string, path: string): boolean {
  return path.length > 0 && text.includes(path);
}
