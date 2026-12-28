import React from "react";
import { Folder } from "lucide-react";
import type { GitFileChange } from "@orquester/api";
import { cn } from "../../lib/cn";
import { FileTypeIcon } from "../../icons/files";
import { PANE_BAR } from "../files/pane-bar";
import { ChangeKindSplit } from "./ChangeKindSplit";
import { LineCounts, StatusMark } from "./StatusMark";
import type { LineCount } from "./use-line-counts";

// Git names an untracked folder whole, "/"-ended: its name is the last part, slash included.
const nameStart = (p: string) => p.lastIndexOf("/", p.length - 2) + 1;
export const dirOf = (p: string) => p.slice(0, nameStart(p));
export const baseName = (p: string) => p.slice(nameStart(p));

/**
 * A repo path as "folder/" muted, then the file name. When it doesn't fit the
 * folder gives way first, so the name — what tells files apart — stays readable;
 * the full path is the tooltip.
 */
export const PathLabel: React.FC<{ path: string; className?: string; nameClassName?: string }> = ({
  path,
  className,
  nameClassName = "text-neutral-100"
}) => {
  const dir = dirOf(path);
  return (
    <span className={cn("flex min-w-0 items-baseline", className)} title={path}>
      {dir && <span className="min-w-0 shrink truncate text-neutral-400">{dir}</span>}
      <span className={cn("min-w-0 max-w-full shrink-0 truncate", nameClassName)}>{baseName(path)}</span>
    </span>
  );
};

/** A changed file in a list: its type, its name, then the folder it is in, which gives way first. */
export const FileLabel: React.FC<{ path: string; oldPath?: string; struck?: boolean }> = ({ path, oldPath, struck }) => {
  const dir = dirOf(path).replace(/\/$/, "");
  return (
    <span className="flex min-w-0 flex-1 items-center gap-2" title={oldPath ? `${oldPath} → ${path}` : path}>
      {path.endsWith("/") ? (
        <Folder size={15} aria-hidden className="shrink-0 text-neutral-400" />
      ) : (
        <FileTypeIcon name={baseName(path)} size={15} className="shrink-0" />
      )}
      <span className="flex min-w-0 flex-1 items-baseline gap-1.5">
        <span className={cn("max-w-full shrink-0 truncate", struck && "text-neutral-400 line-through decoration-neutral-600")}>
          {baseName(path)}
        </span>
        {dir && <span className="min-w-0 shrink truncate text-xs text-neutral-500">{dir}</span>}
      </span>
    </span>
  );
};

/** One row of a list of changed files, in the working tree or in a commit. */
export const FILE_ROW = (active: boolean): string =>
  cn(
    "group flex h-7 w-full cursor-pointer select-none items-center gap-2 rounded-md text-left text-ui transition-colors duration-100 [-webkit-touch-callout:none] coarse:h-10",
    "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
    active ? "bg-neutral-800 text-neutral-50" : "text-neutral-200 can-hover:hover:bg-neutral-900"
  );

/** Arrow keys walk the rows of the list around `event`'s row; Enter and Space open it. */
export function onRowKeyDown(event: React.KeyboardEvent<HTMLElement>, open: () => void): void {
  if (event.target !== event.currentTarget) return;
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    open();
    return;
  }
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  event.preventDefault();
  const rows = [...(event.currentTarget.closest("[data-rows]")?.querySelectorAll<HTMLElement>("[data-row]") ?? [])];
  rows[rows.indexOf(event.currentTarget) + (event.key === "ArrowDown" ? 1 : -1)]?.focus();
}

interface FileStatusListProps {
  files: GitFileChange[];
  selectedPath: string | null;
  onSelect: (path: string) => void;
  checked: Set<string>; // staged-for-commit selection
  /** Ticked, but edited again since: only part of the file is in the commit. */
  partial: Set<string>;
  counts: ReadonlyMap<string, LineCount>;
  onToggle: (path: string) => void;
  onToggleAll: () => void;
  /** Optional trailing per-row affordance (e.g. a ⋯ actions menu). */
  rowAction?: (file: GitFileChange) => React.ReactNode;
}

const Check: React.FC<{
  checked: boolean;
  indeterminate: boolean;
  label: string;
  title?: string;
  onChange: () => void;
}> = ({ checked, indeterminate, label, title, onChange }) => (
  <input
    type="checkbox"
    checked={checked}
    aria-label={label}
    title={title}
    ref={(el) => {
      if (el) el.indeterminate = indeterminate;
    }}
    onChange={onChange}
    className="h-3.5 w-3.5 shrink-0 cursor-pointer accent-neutral-300 coarse:h-[18px] coarse:w-[18px]"
  />
);

/**
 * The working tree's changed files: tick what goes in the commit, open one to
 * read its diff. Files with conflicts come first, with what to do about them.
 */
export const FileStatusList: React.FC<FileStatusListProps> = ({
  files,
  selectedPath,
  onSelect,
  checked,
  partial,
  counts,
  onToggle,
  onToggleAll,
  rowAction
}) => {
  const allChecked = files.length > 0 && files.every((f) => checked.has(f.path) && !partial.has(f.path));
  const someChecked = files.some((f) => checked.has(f.path));
  const conflicts = files.filter((f) => f.status === "conflicted");
  const rest = conflicts.length > 0 ? files.filter((f) => f.status !== "conflicted") : files;

  const row = (file: GitFileChange) => {
    const isActive = file.path === selectedPath;
    const count = counts.get(file.path);
    const conflicted = file.status === "conflicted";
    return (
      <div
        key={file.path}
        data-path={file.path}
        data-row=""
        role="button"
        tabIndex={0}
        aria-current={isActive || undefined}
        onClick={() => onSelect(file.path)}
        onKeyDown={(e) => onRowKeyDown(e, () => onSelect(file.path))}
        className={cn(FILE_ROW(isActive), "pl-1 pr-1.5")}
      >
        {/* The label widens the checkbox's hit area to a finger's size
            without growing the box itself. */}
        <label
          className="-mr-1 flex shrink-0 cursor-pointer items-center self-stretch px-1.5 coarse:px-2.5"
          onClick={(e) => e.stopPropagation()}
        >
          <Check
            checked={checked.has(file.path)}
            indeterminate={partial.has(file.path)}
            label={`Include ${file.path} in the commit`}
            title={
              conflicted
                ? "Tick once its conflicts are resolved"
                : partial.has(file.path)
                  ? "Edited since it was ticked: the newer edits are left out. Click to include them."
                  : undefined
            }
            onChange={() => onToggle(file.path)}
          />
        </label>
        <FileLabel path={file.path} oldPath={file.oldPath} struck={file.status === "deleted"} />
        {count && <LineCounts additions={count.additions} deletions={count.deletions} />}
        <StatusMark status={file.status} />
        {rowAction?.(file)}
      </div>
    );
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className={cn(PANE_BAR, "gap-2 pl-4 pr-3 coarse:pl-3.5")}>
        <label className="flex shrink-0 cursor-pointer items-center gap-2 self-stretch">
          <Check
            checked={allChecked}
            indeterminate={!allChecked && someChecked}
            label={allChecked ? "Unstage all files" : "Stage all files"}
            onChange={onToggleAll}
          />
          <span className="whitespace-nowrap text-xs font-medium tabular-nums text-neutral-400">
            {files.length} changed {files.length === 1 ? "file" : "files"}
          </span>
        </label>
        {/* Files per kind: every file has one, and not every file has a line count. */}
        <ChangeKindSplit files={files} mode="files" className="ml-auto flex-nowrap overflow-hidden" />
      </div>

      <div data-rows="" className="min-h-0 flex-1 overflow-auto px-1.5 pb-2">
        {conflicts.length > 0 && (
          <>
            <p className="px-2.5 pb-1.5 pt-0.5 text-pretty text-xs text-neutral-400">
              <span className="font-medium text-[color:var(--git-conflict)]">
                {conflicts.length === 1 ? "One file has conflicts." : `${conflicts.length} files have conflicts.`}
              </span>{" "}
              Edit out the markers, then tick the file to mark it resolved.
            </p>
            {conflicts.map(row)}
            {rest.length > 0 && <p className="px-2.5 pb-1 pt-3 text-xs font-medium text-neutral-400">Other changes</p>}
          </>
        )}
        {rest.map(row)}
      </div>
    </div>
  );
};
