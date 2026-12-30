/**
 * The uploads of every chat's draft. They run here rather than in the composer, so leaving a chat
 * mid-upload neither stops them nor loses the file: the composer that shows the chat takes their
 * news (`showUploads`), and while none does the chips wait here (`parkUploads`) and a finished one
 * joins the chat's stored draft.
 */

import type { AttachmentRef } from "@orquester/api/agent-chat";
import { attachmentPathOf } from "../../../lib/agent-chat/composer.logic";
import { updateThreadDraft } from "../../../lib/agent-chat/store";
import type { StagedAttachment } from "./ComposerAttachments";
import { composerDraftToPersist, loadComposerDraft, trayAfterSync } from "./composer-draft";
import { textNamesPath } from "./composer-files";
import { prepareImageForUpload } from "./composer-image-fit";
import { withoutPreviews } from "./composer-images";
import { attachmentSizeRejection } from "./composer-submission";

export type UploadFile = (
  file: File,
  meta: { name: string; type: string },
  onProgress: (sent: number, total: number) => void
) => Promise<AttachmentRef>;

export type ChipChange = Partial<Pick<StagedAttachment, "status" | "progress" | "ref" | "error" | "name" | "sizeBytes">>;

const AT_ONCE = 4;
/** By chip key: what a retry needs, for as long as the chip is unsent. */
const files = new Map<string, { sessionId: string; file: File }>();
const shown = new Map<string, (key: string, change: ChipChange) => void>();
const parked = new Map<string, StagedAttachment[]>();

export const uploadedFile = (key: string): File | undefined => files.get(key)?.file;
export const forgetUpload = (key: string): void => void files.delete(key);
/** The chat's message went out: its files are no longer retried. */
export function forgetUploads(sessionId: string): void {
  for (const [key, upload] of files) if (upload.sessionId === sessionId) files.delete(key);
}

export function uploadFiles(sessionId: string, staged: readonly { key: string; file: File }[], upload: UploadFile): void {
  for (const { key, file } of staged) files.set(key, { sessionId, file });
  // Large drops must not decode every full-resolution photo at once. The chips and their
  // image numbers are already in drop order, independent of upload completion order.
  const pending = staged.values();
  const batch = async (): Promise<void> => {
    for (const { key } of pending) await uploadOne(sessionId, key, upload);
  };
  for (let i = 0; i < Math.min(AT_ONCE, staged.length); i++) void batch();
}

/** Uploads a chip's file (again). A chip removed meanwhile is neither resurrected nor written into the text. */
async function uploadOne(sessionId: string, key: string, upload: UploadFile): Promise<void> {
  const staged = uploadedFile(key);
  if (!staged) return;
  try {
    // A large photo goes up at the provider's size, still as a binary stream; a retry reuses the
    // smaller file. Its byte limit is checked here, after the shrink (`attachmentRejectionReason`'s
    // `downscales`).
    const file = await prepareImageForUpload(staged);
    if (!files.has(key)) return;
    files.set(key, { sessionId, file });
    const tooLarge = attachmentSizeRejection(file.name, file.size, file.type);
    if (tooLarge) throw new Error(tooLarge);
    let percent = 0;
    const ref = await upload(file, { name: file.name, type: file.type }, (sent, total) => {
      // One render per whole percent, however often the transport reports.
      const next = total > 0 ? Math.floor((sent / total) * 100) : 0;
      if (next === percent) return;
      percent = next;
      change(sessionId, key, { progress: next / 100 });
    });
    change(sessionId, key, { status: "ready", progress: 1, ref, name: file.name, sizeBytes: file.size });
  } catch (error) {
    change(sessionId, key, { status: "failed", error: error instanceof Error ? error.message : "Upload failed" });
  }
}

function change(sessionId: string, key: string, next: ChipChange): void {
  if (!files.has(key)) return;
  const show = shown.get(sessionId);
  if (show) return show(key, next);
  const chips = parked.get(sessionId);
  if (!chips) return;
  const changed = chips.map((chip) => (chip.key === key ? { ...chip, ...next } : chip));
  parked.set(sessionId, changed);
  if (!next.ref) return;
  const { ref } = next;
  updateThreadDraft(sessionId, (draft) => {
    const { attachments, quotes } = loadComposerDraft(draft);
    // In the tray's order: each `[Image #N]` of the text names the image it was typed for.
    const order = trayAfterSync(chips, attachments).map((chip) => (chip.key === key ? { ...chip, ...next } : chip));
    parked.set(sessionId, order);
    const path = attachmentPathOf(ref);
    const text = ref.mimeType?.startsWith("image/") || path === undefined || textNamesPath(draft.text, path)
      ? draft.text
      : `${draft.text}${draft.text && !/\s$/.test(draft.text) ? " " : ""}${path}`;
    return composerDraftToPersist({ text, attachments: order, quotes });
  });
}

/** The composer of a chat shows its uploads until the returned release. */
export function showUploads(sessionId: string, show: (key: string, change: ChipChange) => void): () => void {
  shown.set(sessionId, show);
  parked.delete(sessionId);
  return () => {
    if (shown.get(sessionId) === show) shown.delete(sessionId);
  };
}

/** The chat's composer is going away with these chips. */
export function parkUploads(sessionId: string, chips: readonly StagedAttachment[]): void {
  for (const { key, status } of chips) if (status === "ready") files.delete(key);
  if (chips.every(({ status }) => status === "ready")) return;
  // The composer revokes the pictures of the uploaded ones.
  parked.set(sessionId, chips.map((chip) => (chip.status === "ready" ? withoutPreviews([chip])[0]! : chip)));
}

/** The tray a returning composer shows: the stored draft's chips, and the ones parked here. */
export const trayWithParked = (sessionId: string, loaded: readonly StagedAttachment[]): StagedAttachment[] =>
  trayAfterSync(parked.get(sessionId) ?? [], loaded);
