import React from "react";
import type { GitFileChange, GitFileStatus } from "@orquester/api";
import { cn } from "../../lib/cn";
import { ChangeKindSplit } from "./ChangeKindSplit";

/** Single-letter badge for a status, matching git's porcelain letters. */
const STATUS_LETTER: Record<GitFileStatus, string> = {
  modified: "M",
  added: "A",
  deleted: "D",
  renamed: "R",
  copied: "C",
  typechange: "T",
  untracked: "?",
  conflicted: "U"
};

/**
 * Status letter colors (see the git-tab spec). Five CATEGORIES, not five
 * severities — collapsing them onto danger/warn/ok/info would make "modified"
 * and "conflicted" the same colour — so they live as their own per-mode
 * variables (`--git-*` in styles/globals.css, the `--diff-*` precedent).
 * Dark keeps the original Tailwind shades; light darkens each hue for white.
 */
const STATUS_COLOR: Record<GitFileStatus, string> = {
  modified: "text-[color:var(--git-modified)]",
  added: "text-[color:var(--git-added)]",
  deleted: "text-[color:var(--git-deleted)]",
  renamed: "text-[color:var(--git-renamed)]",
  copied: "text-[color:var(--git-renamed)]",
  typechange: "text-[color:var(--git-modified)]",
  untracked: "text-[color:var(--git-added)]",
  conflicted: "text-[color:var(--git-conflict)]"
};

const dirOf = (p: string) => {
  const i = p.lastIndexOf("/");
  return i < 0 ? "" : p.slice(0, i + 1);
};
const baseName = (p: string) => p.slice(p.lastIndexOf("/") + 1);

/**
 * A repo path as "folder/" muted, then the file name. When it doesn't fit the
 * folder gives way first, so the name — what tells files apart — stays readable;
 * the full path is the tooltip.
 */
export const PathLabel: React.FC<{ path: string; className?: string; nameClassName?: string }> = ({
  path,
  className,
  nameClassName = "text-neutral-200"
}) => {
  const dir = dirOf(path);
  return (
    <span className={cn("flex min-w-0 items-baseline", className)} title={path}>
      {dir && <span className="min-w-0 shrink truncate text-neutral-500">{dir}</span>}
      <span className={cn("min-w-0 max-w-full shrink-0 truncate", nameClassName)}>{baseName(path)}</span>
    </span>
  );
};

interface FileStatusListProps {
  files: GitFileChange[];
  selectedPath: string | null;
  onSelect: (path: string) => void;
  checked: Set<string>; // staged-for-commit selection
  onToggle: (path: string) => void;
  onToggleAll: () => void;
  /** Optional trailing per-row affordance (e.g. a ⋯ actions menu). */
  rowAction?: (file: GitFileChange) => React.ReactNode;
}

/**
 * The working-tree changed-files list (GitHub-Desktop style): a select-all
 * header, then one selectable row per file with a per-row checkbox, a colored
 * status letter, and a dir/filename split path. Mirrors FileBrowser row styling.
 */
export const FileStatusList: React.FC<FileStatusListProps> = ({
  files,
  selectedPath,
  onSelect,
  checked,
  onToggle,
  onToggleAll,
  rowAction
}) => {
  const allChecked = files.length > 0 && files.every((f) => checked.has(f.path));
  const someChecked = files.some((f) => checked.has(f.path));

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-neutral-800 px-2.5 coarse:h-11">
        <label className="flex shrink-0 cursor-pointer items-center gap-2 coarse:-ml-1 coarse:py-2 coarse:pl-1 coarse:pr-2">
          <input
            type="checkbox"
            checked={allChecked}
            aria-label={allChecked ? "Unstage all files" : "Stage all files"}
            ref={(el) => {
              if (el) el.indeterminate = !allChecked && someChecked;
            }}
            onChange={onToggleAll}
            className="h-3.5 w-3.5 shrink-0 accent-neutral-300 coarse:h-5 coarse:w-5"
          />
          <span className="whitespace-nowrap text-xs text-neutral-500">
            {files.length} changed {files.length === 1 ? "file" : "files"}
          </span>
        </label>
        {/* The working tree's status knows paths, not line counts: files per kind. */}
        <ChangeKindSplit files={files} mode="files" className="ml-auto flex-nowrap overflow-hidden" />
      </div>

      <div className="min-h-0 flex-1 overflow-auto py-1">
        {files.map((file) => {
          const isActive = file.path === selectedPath;
          return (
            <div
              key={file.path}
              data-path={file.path}
              role="button"
              tabIndex={0}
              aria-current={isActive || undefined}
              onClick={() => onSelect(file.path)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(file.path);
                }
              }}
              className={cn(
                "group flex w-full cursor-pointer select-none items-center gap-2 py-1 pl-2.5 pr-2 text-left text-sm [-webkit-touch-callout:none] coarse:py-0.5",
                "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
                isActive ? "bg-neutral-800 text-neutral-100" : "text-neutral-300 can-hover:hover:bg-neutral-900"
              )}
            >
              {/* The label widens the checkbox's hit area to a finger's size
                  without growing the box itself. */}
              <label
                className="-my-1 -ml-1 flex shrink-0 cursor-pointer items-center p-1 coarse:-my-0.5 coarse:-ml-2 coarse:p-2.5"
                onClick={(e) => e.stopPropagation()}
              >
                <input
                  type="checkbox"
                  checked={checked.has(file.path)}
                  aria-label={`Include ${file.path} in the commit`}
                  onChange={() => onToggle(file.path)}
                  className="h-3.5 w-3.5 shrink-0 accent-neutral-300 coarse:h-[18px] coarse:w-[18px]"
                />
              </label>
              <PathLabel path={file.path} className="flex-1" />
              <span
                className={cn("w-3 shrink-0 text-center font-mono text-xs", STATUS_COLOR[file.status])}
                title={file.status}
              >
                <span aria-hidden>{STATUS_LETTER[file.status]}</span>
                <span className="sr-only">{file.status}</span>
              </span>
              {rowAction?.(file)}
            </div>
          );
        })}
      </div>
    </div>
  );
};
