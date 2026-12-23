import React from "react";
import { FileTypeIcon } from "../../../../icons/files";
import { cn } from "../../../../lib/cn";
import { DIFF_TEXT, DiffHunks } from "../../../git/DiffView";
import { parseUnifiedDiff } from "../../../git/git-diff";
import { looksLikeUnifiedDiff } from "../row-format";
import { countDiffLines, splitUnifiedDiff } from "../unified-diff";
import { shortenPath } from "../../../../lib/agent-chat/presentation.logic";

/**
 * A file change rendered as a real unified diff, with click-through.
 *
 * The daemon hands a file-change activity's patch through the slimmed `detail`
 * field; when it parses as a diff the git tab's own rows draw it. Clicking the
 * file heading opens it in an editor tab (§7.3); with no `onOpenFile` the
 * heading is plain.
 */
export const InlineDiff = React.memo(function InlineDiff({
  diff,
  workspaceRoot,
  onOpenFile
}: {
  diff: string;
  workspaceRoot: string | undefined;
  onOpenFile: ((path: string) => void) | null;
}): React.ReactElement {
  const files = React.useMemo(() => splitUnifiedDiff(diff), [diff]);
  if (files.length === 0) {
    return (
      <pre className="ac-scroll-thin max-h-64 select-text overflow-auto overscroll-contain whitespace-pre-wrap break-words rounded-lg bg-neutral-900 px-3.5 py-2.5 font-mono text-xs leading-[1.6] text-neutral-400">
        {diff}
      </pre>
    );
  }
  return (
    <div className="flex flex-col gap-2">
      {files.map((file) => {
        const parsed = parseUnifiedDiff(file.patch);
        const stat = countDiffLines(file.patch);
        const heading = (
          <>
            <FileTypeIcon name={file.path} size={14} className="shrink-0" />
            <span className="min-w-0 flex-1 truncate font-mono text-xs text-neutral-200" title={file.path}>
              {shortenPath(file.path, workspaceRoot)}
            </span>
            <span className="ac-tabular shrink-0 text-xs">
              <span className="text-[color:var(--diff-add-fg)]">+{stat.additions}</span>{" "}
              <span className="text-[color:var(--diff-del-fg)]">−{stat.deletions}</span>
            </span>
          </>
        );
        return (
          <div key={file.path} className="overflow-hidden rounded-lg bg-neutral-900 ring-1 ring-inset ring-neutral-800/60">
            {onOpenFile ? (
              <button
                type="button"
                onClick={() => onOpenFile(file.path)}
                className="flex min-h-8 w-full min-w-0 items-center gap-2 px-3 text-left transition-colors can-hover:hover:bg-neutral-800/60 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent coarse:min-h-10"
              >
                {heading}
              </button>
            ) : (
              <div className="flex min-h-8 w-full min-w-0 items-center gap-2 px-3">{heading}</div>
            )}
            {file.binary ? (
              <div className="px-3 pb-2 text-xs text-neutral-500">Binary file</div>
            ) : (
              <div className={cn(DIFF_TEXT, "ac-scroll-thin max-h-80 select-text overflow-auto overscroll-contain border-t border-neutral-800/60 pb-1.5 short:max-h-48")}>
                <DiffHunks hunks={parsed.hunks} path={file.path} />
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
});

export { looksLikeUnifiedDiff };
