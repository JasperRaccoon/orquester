import { useCallback, useRef, useState } from "react";
import { MAX_UPLOAD_BYTES } from "@orquester/api";
import type { ApiClient } from "../../lib/api-client";
import type { UploadItem } from "../../lib/files";
import { BatchProgress, type UploadProgress } from "../../lib/upload-progress";

const MAX_UPLOAD_MB = Math.round(MAX_UPLOAD_BYTES / (1024 * 1024));
const MAX_UPLOAD_FILES = 500; // big-folder confirm threshold
// Big-folder confirm threshold. Kept above the single-file cap so one large
// (but allowed) file never trips the "large folder?" prompt on its own.
const MAX_UPLOAD_TOTAL_BYTES = 2 * MAX_UPLOAD_BYTES;

export type ConflictChoice = "replace" | "skip" | "keepBoth";

export interface ConflictPrompt {
  /** The relative path that already exists. */
  relativePath: string;
  /** What's already there — "dir" hides Replace (would delete a subtree). */
  kind: "file" | "dir";
  /** Conflicts left after this one (for the "apply to all" copy). */
  remaining: number;
  /** Called by the modal with the user's choice. */
  resolve: (choice: ConflictChoice, applyToAll: boolean) => void;
}

export interface UploadStatus {
  text: string;
  error?: boolean;
  /** Present while bytes are moving — the surface renders a bar instead of text. */
  progress?: UploadProgress;
}

export interface UseFileUpload {
  status: UploadStatus | null;
  conflict: ConflictPrompt | null;
  bigFolder: { count: number; bytes: number } | null;
  confirmBigFolder: () => void;
  cancelBigFolder: () => void;
  /** Upload items into destDir; refreshes the dirs that received files. */
  start: (destDir: string, items: UploadItem[]) => Promise<void>;
}

/** destDir plus each intermediate directory along relativePath (filename dropped). */
function touchedDirs(destDir: string, relativePath: string): string[] {
  const segs = relativePath.split("/");
  segs.pop(); // drop the filename — we want the directories that hold files
  const dirs: string[] = [];
  let cur = destDir;
  for (const seg of segs) {
    cur = `${cur}/${seg}`;
    dirs.push(cur);
  }
  return dirs;
}

/**
 * Drives an upload (Approach B): pass 1 writes every file exclusively
 * (onConflict:"error") so clean files land immediately and existing targets
 * come back tagged; then a single prompt (with apply-to-all) resolves conflicts
 * and pass 2 re-sends them as overwrite/rename. A big-folder confirmation gates
 * accidental node_modules-sized drops. The two interactive pauses (big-folder
 * confirm, per-conflict prompt) are modal awaits via captured promise resolvers.
 */
export function useFileUpload(api: ApiClient, onUploaded: (destDir: string) => void): UseFileUpload {
  const [status, setStatus] = useState<UploadStatus | null>(null);
  const [conflict, setConflict] = useState<ConflictPrompt | null>(null);
  const [bigFolder, setBigFolder] = useState<{ count: number; bytes: number } | null>(null);
  const bigFolderResolve = useRef<((ok: boolean) => void) | null>(null);
  // The interactive pauses (big-folder confirm, per-conflict prompt) share a
  // single resolver/state slot, so a second concurrent run would orphan the
  // first's awaited promise (hangs forever) and clobber its conflict decisions.
  // Serialize: drop overlapping invocations while one is mid-flight.
  const isRunning = useRef(false);

  const confirmBigFolder = useCallback(() => bigFolderResolve.current?.(true), []);
  const cancelBigFolder = useCallback(() => bigFolderResolve.current?.(false), []);

  const start = useCallback(
    async (destDir: string, items: UploadItem[]) => {
      // Drop overlapping runs — the shared modal-await slots (bigFolderResolve /
      // the conflict prompt) can't serve two at once; a second run would orphan
      // the first's awaited promise. Serialize on a single in-flight upload, and
      // tell the user rather than silently discarding the second batch.
      if (isRunning.current) {
        setStatus({ text: "An upload is already in progress…" });
        return;
      }
      isRunning.current = true;
      try {
        const usable = items.filter((it) => it.file.size > 0);
        const oversized = usable.filter((it) => it.file.size > MAX_UPLOAD_BYTES);
        const toUpload = usable.filter((it) => it.file.size <= MAX_UPLOAD_BYTES);
        if (toUpload.length === 0) {
          setStatus(
            oversized.length > 0
              ? { text: `Skipped ${oversized.length} ${oversized.length === 1 ? "file" : "files"} over ${MAX_UPLOAD_MB} MB`, error: true }
              : null
          );
          return;
        }

        // Big-folder guard — await the confirm modal.
        const totalBytes = toUpload.reduce((sum, it) => sum + it.file.size, 0);
        if (toUpload.length > MAX_UPLOAD_FILES || totalBytes > MAX_UPLOAD_TOTAL_BYTES) {
          const ok = await new Promise<boolean>((res) => {
            bigFolderResolve.current = res;
            setBigFolder({ count: toUpload.length, bytes: totalBytes });
          });
          setBigFolder(null);
          bigFolderResolve.current = null;
          if (!ok) {
            setStatus(null);
            return;
          }
        }

        // Dirs that received files — refreshed/expanded on completion so a
        // dropped nested subtree shows its contents, not just the top folder.
        const touched = new Set<string>([destDir]);
        const refresh = () => {
          // Cap the fan-out: a giant drop would otherwise fire one listFiles per
          // subdir. Above the cap just refresh destDir (deep dirs load on expand).
          if (touched.size > 50) {
            onUploaded(destDir);
          } else {
            touched.forEach((dir) => onUploaded(dir));
          }
        };

        // Pass 1 — exclusive write; collect conflicts and failures.
        const conflicts: { item: UploadItem; kind: "file" | "dir" }[] = [];
        let failed = 0;
        const batch = new BatchProgress(
          toUpload.map((it) => it.file.size),
          (progress) => setStatus({ text: `Uploading ${progress.fileIndex}/${progress.fileCount}…`, progress })
        );
        for (const [i, item] of toUpload.entries()) {
          batch.begin(i, item.file.name);
          try {
            const res = await api.uploadFsEntry(
              { destDir, relativePath: item.relativePath, onConflict: "error" },
              item.file,
              batch.onBytes
            );
            batch.finish();
            if (res.conflict) {
              conflicts.push({ item, kind: res.conflictKind === "dir" ? "dir" : "file" });
            } else {
              touchedDirs(destDir, item.relativePath).forEach((dir) => touched.add(dir));
            }
          } catch {
            failed++;
          }
        }
        refresh();

        // Resolve conflicts — one prompt at a time, with apply-to-all.
        let replaced = 0;
        let kept = 0;
        let skipped = 0;
        let bulk: ConflictChoice | null = null;
        if (conflicts.length > 0) {
          setStatus({ text: `Resolving ${conflicts.length} ${conflicts.length === 1 ? "conflict" : "conflicts"}…` });
        }
        for (let i = 0; i < conflicts.length; i++) {
          const c = conflicts[i];
          let choice = bulk;
          if (!choice) {
            const decision = await new Promise<{ choice: ConflictChoice; all: boolean }>((res) => {
              setConflict({
                relativePath: c.item.relativePath,
                kind: c.kind,
                remaining: conflicts.length - i - 1,
                resolve: (ch, all) => res({ choice: ch, all })
              });
            });
            setConflict(null);
            choice = decision.choice;
            if (decision.all) {
              bulk = decision.choice;
            }
          }
          if (choice === "skip") {
            skipped++;
            continue;
          }
          // A dir clash can't be replaced — coerce defensively to rename.
          const policy = choice === "replace" && c.kind !== "dir" ? "overwrite" : "rename";
          // Pass 2 re-sends the file, so it gets its own bar (one file at a time).
          const again = new BatchProgress([c.item.file.size], (progress) =>
            setStatus({ text: `Resolving ${conflicts.length} ${conflicts.length === 1 ? "conflict" : "conflicts"}…`, progress })
          );
          again.begin(0, c.item.file.name);
          try {
            const res = await api.uploadFsEntry(
              { destDir, relativePath: c.item.relativePath, onConflict: policy },
              c.item.file,
              again.onBytes
            );
            // An intermediate path segment that is itself a FILE makes mkdir fail
            // (ENOTDIR/EEXIST) regardless of onConflict, so the daemon re-reports a
            // conflict and writes nothing. Re-sending the same path can't resolve
            // it — count it as failed, never as a phantom Replaced/Kept-both.
            if (res.conflict) {
              failed++;
            } else {
              touchedDirs(destDir, c.item.relativePath).forEach((dir) => touched.add(dir));
              if (policy === "overwrite") {
                replaced++;
              } else {
                kept++;
              }
            }
          } catch {
            failed++;
          }
        }
        if (conflicts.length > 0) {
          refresh();
        }

        const parts: string[] = [];
        if (replaced) parts.push(`Replaced ${replaced}`);
        if (kept) parts.push(`Kept both ${kept}`);
        if (skipped) parts.push(`Skipped ${skipped}`);
        if (oversized.length) parts.push(`Skipped ${oversized.length} over ${MAX_UPLOAD_MB} MB`);
        if (failed) parts.push(`${failed} failed`);
        setStatus(parts.length ? { text: parts.join(" · "), error: oversized.length > 0 || failed > 0 } : null);
      } finally {
        isRunning.current = false;
      }
    },
    [api, onUploaded]
  );

  return { status, conflict, bigFolder, confirmBigFolder, cancelBigFolder, start };
}
