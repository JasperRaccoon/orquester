import React, { useEffect, useState } from "react";
import { FileWarning } from "lucide-react";
import { Button, Modal } from "../ui";
import type { ConflictChoice, ConflictPrompt } from "./use-file-upload";

/**
 * Per-conflict upload prompt: shows the existing target's relative path and
 * offers Replace / Skip / Keep both. "Apply to all remaining" reuses the choice
 * for the rest of this upload. When a DIRECTORY already occupies the path,
 * Replace is hidden — replacing a subtree with a file would delete it.
 */
export const UploadConflictModal: React.FC<{ prompt: ConflictPrompt | null }> = ({ prompt }) => {
  const [all, setAll] = useState(false);
  useEffect(() => {
    if (prompt) {
      setAll(false);
    }
  }, [prompt]);

  if (!prompt) {
    return null;
  }
  const isDir = prompt.kind === "dir";
  const choose = (choice: ConflictChoice) => prompt.resolve(choice, all);

  // Dismiss (Esc / backdrop) skips ONLY the current conflict — never the whole
  // batch — by ignoring the "apply to all" checkbox, so an incidental dismiss
  // gesture can't silently skip every remaining conflict.
  return (
    <Modal
      open
      onClose={() => prompt.resolve("skip", false)}
      className="max-w-md"
      ariaLabel={isDir ? "A folder already exists here" : "This file already exists"}
    >
      <div className="w-full overflow-y-auto p-5">
        <div className="mb-3 flex items-center gap-2.5">
          <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-warn-500/10 text-warn">
            <FileWarning size={16} aria-hidden />
          </span>
          <p className="min-w-0 text-sm font-medium text-neutral-100">
            {isDir ? "A folder already exists here" : "This file already exists"}
          </p>
        </div>

        <p className="text-sm leading-relaxed text-neutral-400 [overflow-wrap:anywhere]">
          <code className="text-neutral-300">{prompt.relativePath}</code>
          {isDir ? " is a folder in the project, so a file can't replace it." : " is already in the project."}
        </p>

        {prompt.remaining > 0 && (
          <label className="mt-3 flex cursor-pointer items-center gap-2 py-1 text-xs text-neutral-400 coarse:py-2 coarse:text-sm">
            <input
              type="checkbox"
              checked={all}
              onChange={(e) => setAll(e.target.checked)}
              className="h-3.5 w-3.5 shrink-0 coarse:h-5 coarse:w-5"
            />
            {prompt.remaining === 1 ? "Do the same for the other conflict" : `Do the same for the other ${prompt.remaining} conflicts`}
          </label>
        )}

        {/* Stacked full-width on a phone (Replace on top, in thumb reach); a row from `sm` up. */}
        <div className="mt-4 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <Button variant="ghost" size="sm" className="w-full sm:w-auto" onClick={() => choose("skip")}>
            Skip
          </Button>
          <Button variant="secondary" size="sm" className="w-full sm:w-auto" onClick={() => choose("keepBoth")}>
            Keep both
          </Button>
          {!isDir && (
            <Button
              size="sm"
              variant="danger"
              onClick={() => choose("replace")}
              className="w-full sm:w-auto"
            >
              Replace
            </Button>
          )}
        </div>
      </div>
    </Modal>
  );
};
