/**
 * `[Image #N]` placeholders: N is the image's 1-based position among the staged
 * images, the order the adapters send them. One is inserted at the caret when
 * an image is staged; removing the image drops its placeholder and renumbers
 * the later ones, where the Claude CLI leaves stale numbers behind.
 */

const PLACEHOLDER = /\[Image #(\d+)\]/g;

export function imagePlaceholder(n: number): string {
  return `[Image #${n}]`;
}

/** 1-based index of the image among the staged images, or null for a file. */
export function imageOrdinal(
  attachments: readonly { key: string; mimeType: string }[],
  key: string
): number | null {
  let ordinal = 0;
  for (const attachment of attachments) {
    if (!attachment.mimeType.startsWith("image/")) continue;
    ordinal += 1;
    if (attachment.key === key) return ordinal;
  }
  return null;
}

/**
 * Remove every `[Image #n]` and renumber the placeholders above it. One space
 * beside a removed placeholder goes with it so "a [Image #1] b" reads "a b".
 */
export function removeImagePlaceholder(text: string, n: number): string {
  const dropped = text.replace(new RegExp(`\\s?\\[Image #${n}\\](?=\\s|$)|\\[Image #${n}\\]`, "g"), "");
  return dropped.replace(PLACEHOLDER, (match, digits: string) => {
    const index = Number(digits);
    return index > n ? imagePlaceholder(index - 1) : match;
  });
}

/**
 * Release the object URLs behind image chips (thumbnail + hover preview).
 * Called when a chip is removed, when the draft is sent, on a thread swap and
 * on unmount — a URL that outlives its chip pins the whole file in memory.
 */
export function revokeImagePreviews(
  attachments: readonly { previewUrl?: string }[]
): void {
  for (const attachment of attachments) {
    if (attachment.previewUrl) URL.revokeObjectURL(attachment.previewUrl);
  }
}

/**
 * The chips a failed send hands back to the draft. `submit` revoked their
 * preview URLs when it emptied the tray, so each one drops its dead URL and an
 * image chip resolves its preview again lazily, through the read-back route,
 * exactly as a reloaded chip does.
 */
export function withoutPreviews<A extends { previewUrl?: string }>(attachments: readonly A[]): A[] {
  return attachments.map((attachment) => {
    if (attachment.previewUrl === undefined) return attachment;
    const { previewUrl: _revoked, ...chip } = attachment;
    return chip as A;
  });
}
