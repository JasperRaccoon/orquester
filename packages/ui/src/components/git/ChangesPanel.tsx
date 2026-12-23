import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, Copy, GitCommitHorizontal, Loader2, MoreVertical, Undo2 } from "lucide-react";
import type { GitFileChange, GitStatusResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { Button, ConfirmDialog, ContextMenu, Input, ResizeHandle, type ContextMenuItem } from "../ui";
import { DiffView } from "./DiffView";
import { FileStatusList, PathLabel } from "./FileStatusList";
import { StashSection } from "./StashSection";
import { useApi } from "../../context/orquester-context";
import { useIsDesktop } from "../../hooks";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import { useElementWidth } from "../../hooks/use-element-width";
import { copyText } from "../../lib/clipboard";
import { useAppStore, usePaneSizes } from "../../store/app";
import { PANE_DEFAULTS, PANE_FLEX_RESERVE, clampPaneWidth } from "../../lib/panel-sizes";

/** Room the row needs for the list beside a readable diff (default list + ~310px). */
const fitsSideBySide = (width: number) => width >= 600;

interface MenuState {
  x: number;
  y: number;
  file: GitFileChange;
}

interface ChangesPanelProps {
  projectPath: string;
  status: GitStatusResponse | null;
  onChanged: () => void;
  /** Bumped by GitView after every mutation — re-reads the stash list. */
  reloadToken: number;
  /** Surface a failed op (stash) in GitView's error banner. */
  onError: (error: unknown) => void;
}

/**
 * GitHub-Desktop-style default commit summary for a single-file changeset:
 * "<verb> <basename>" with Create/Update/Delete chosen by the file's status.
 */
function suggestedCommitSummary(file: GitFileChange): string {
  const name = file.path.slice(file.path.lastIndexOf("/") + 1);
  switch (file.status) {
    case "added":
    case "untracked":
      return `Create ${name}`;
    case "deleted":
      return `Delete ${name}`;
    default:
      return `Update ${name}`;
  }
}

/**
 * The Changes tab (GitHub-Desktop style): the working-tree file list plus a
 * commit box on the left, the selected file's diff on the right. Checkboxes are
 * the staged-for-commit selection — toggling stages/unstages via the daemon and
 * triggers a status refresh. Discard lives behind a right-click confirm.
 */
export const ChangesPanel: React.FC<ChangesPanelProps> = ({
  projectPath,
  status,
  onChanged,
  reloadToken,
  onError
}) => {
  const api = useApi();
  const isDesktop = useIsDesktop();
  const setPaneSize = useAppStore((s) => s.setPaneSize);
  const resetPaneSize = useAppStore((s) => s.resetPaneSize);
  // The flex row (list pane + seam + diff), measured live for the seam clamp.
  const rowRef = useRef<HTMLDivElement | null>(null);
  // List and diff side by side only when the row has room for both — a tablet,
  // a phone held sideways or a grid cell is md+ yet too narrow, and gets the
  // phone's list-then-diff stack instead.
  const [measureRow, roomy] = useElementWidth<HTMLDivElement, boolean>(fitsSideBySide);
  const split = roomy ?? isDesktop;
  const setRowRef = useCallback(
    (node: HTMLDivElement | null) => {
      rowRef.current = node;
      measureRow(node);
    },
    [measureRow]
  );
  const listWidth = usePaneSizes().gitChanges ?? PANE_DEFAULTS.gitChanges;
  const files = useMemo(() => status?.files ?? [], [status]);
  const branch = status?.branch;

  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [diff, setDiff] = useState("");
  const [diffBinary, setDiffBinary] = useState(false);
  const [diffLoading, setDiffLoading] = useState(false);
  const [summary, setSummary] = useState("");
  const [description, setDescription] = useState("");
  const [committing, setCommitting] = useState(false);
  const [menu, setMenu] = useState<MenuState | null>(null);
  // The file whose Discard is awaiting confirmation.
  const [discarding, setDiscarding] = useState<GitFileChange | null>(null);

  // The staged selection mirrors the index: files git reports as staged. Kept in
  // sync with the latest status so a refresh reconciles optimistic toggles.
  const [checked, setChecked] = useState<Set<string>>(new Set());
  // Count of stage/unstage ops in flight. While > 0 we don't reconcile `checked`
  // from status, so a background 3s poll landing mid-toggle can't flicker the
  // just-clicked checkbox back off before the op commits to the index.
  const inFlight = useRef(0);
  useEffect(() => {
    if (inFlight.current > 0) return;
    setChecked(new Set(files.filter((f) => f.staged).map((f) => f.path)));
  }, [files]);

  // Keep a valid selection as the file list changes (commits, discards, …).
  // Auto-opening the first file is a side-by-side convenience: that
  // layout wants the diff pane populated. On mobile this panel is a master/detail
  // stack, so it must land on the file list — auto-selecting would skip straight
  // to a diff, and a vanished selection returns to the list (not another diff).
  useEffect(() => {
    if (selectedPath && !files.some((f) => f.path === selectedPath)) {
      setSelectedPath(roomy === true ? files[0]?.path ?? null : null);
    } else if (!selectedPath && files.length > 0 && roomy === true) {
      setSelectedPath(files[0].path);
    }
    // `roomy`, not `split`: wait for the row's measured width, so a tablet's
    // first render (md+, not yet measured) can't skip its list.
  }, [files, selectedPath, roomy]);

  // A stable signature for the selected file's change state. `status` is re-fetched
  // on GitView's 3s poll, so `files` gets a fresh reference each tick; keying the
  // diff effect on this signature instead of the whole `files` array keeps a
  // background refresh from re-running the fetch (and flashing DiffView's
  // "Loading diff…" placeholder, resetting scroll) when nothing actually changed.
  const selectedSignature = useMemo(() => {
    const file = files.find((f) => f.path === selectedPath);
    return file ? `${file.path}|${file.staged}|${file.unstaged}` : "";
  }, [files, selectedPath]);

  const selectedFile = files.find((f) => f.path === selectedPath);

  // Fetch the selected file's diff: prefer unstaged changes, fall back to staged.
  useEffect(() => {
    if (!selectedPath) {
      setDiff("");
      setDiffBinary(false);
      return;
    }
    const file = files.find((f) => f.path === selectedPath);
    const staged = file ? !file.unstaged && file.staged : false;
    let active = true;
    setDiffLoading(true);
    api
      .gitDiff(projectPath, selectedPath, { staged })
      .then((res) => {
        if (!active) return;
        setDiff(res.diff);
        setDiffBinary(res.binary);
        setDiffLoading(false);
      })
      .catch(() => {
        if (!active) return;
        setDiff("");
        setDiffBinary(false);
        setDiffLoading(false);
      });
    return () => {
      active = false;
    };
    // Deps use `selectedSignature` (path + staged/unstaged flags) rather than the
    // whole `files` array: a 3s poll returns a fresh `files` reference every tick,
    // but the signature only changes when the selected file's state actually does,
    // so a no-op refresh no longer re-runs this fetch and flashes the placeholder.
  }, [api, projectPath, selectedPath, selectedSignature]);

  const stage = useCallback(
    async (paths: string[], stageIt: boolean) => {
      // Optimistic: the checkbox flips immediately, the refresh reconciles.
      setChecked((prev) => {
        const next = new Set(prev);
        for (const p of paths) {
          if (stageIt) next.add(p);
          else next.delete(p);
        }
        return next;
      });
      inFlight.current += 1;
      try {
        if (stageIt) await api.gitStage(projectPath, paths);
        else await api.gitUnstage(projectPath, paths);
      } catch (error) {
        // The refresh below puts the checkbox back; say why it didn't stick.
        onError(error);
      } finally {
        inFlight.current -= 1;
        onChanged();
      }
    },
    [api, projectPath, onChanged, onError]
  );

  const toggle = (path: string) => void stage([path], !checked.has(path));
  const toggleAll = () => {
    const allChecked = files.length > 0 && files.every((f) => checked.has(f.path));
    void stage(
      files.map((f) => f.path),
      !allChecked
    );
  };

  const discard = async (file: GitFileChange) => {
    try {
      await api.gitDiscard(projectPath, [file.path]);
    } catch (error) {
      onError(error);
    } finally {
      onChanged();
    }
  };

  // Right click, or a long press on touch, on a row opens its actions.
  const longPress = useLongPress((point, target) => {
    const row = target instanceof Element ? target.closest<HTMLElement>("[data-path]") : null;
    const file = row && files.find((f) => f.path === row.dataset.path);
    if (file) setMenu({ x: point.x, y: point.y, file });
  });

  // Only one changed file → offer a GitHub-Desktop-style default summary shown as
  // the input's placeholder; committing with the box empty uses it.
  const suggestion = files.length === 1 ? suggestedCommitSummary(files[0]) : "";
  const effectiveSummary = summary.trim() || suggestion;
  const canCommit = effectiveSummary.length > 0 && checked.size > 0 && !committing;
  const commit = async () => {
    if (!canCommit) {
      return;
    }
    setCommitting(true);
    try {
      await api.gitCommit({
        path: projectPath,
        summary: effectiveSummary,
        description: description.trim() || undefined
      });
      setSummary("");
      setDescription("");
      onChanged();
    } catch (error) {
      // The box keeps what was typed; the banner says why the commit failed.
      onError(error);
    } finally {
      setCommitting(false);
    }
  };

  const stashSection = (
    <StashSection
      projectPath={projectPath}
      hasChanges={files.length > 0}
      reloadToken={reloadToken}
      onChanged={onChanged}
      onError={onError}
    />
  );

  // The first status read hasn't answered yet: don't claim "no changes".
  if (status === null) {
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center gap-2 text-xs text-neutral-500" role="status">
        <Loader2 size={13} className="animate-spin motion-reduce:animate-none" aria-hidden />
        Reading changes…
      </div>
    );
  }

  // No working changes: the stash strip stays mounted below the empty state —
  // an empty tree is exactly when you want to restore one.
  if (files.length === 0) {
    return (
      <div className="flex min-h-0 flex-1 flex-col bg-neutral-950">
        <div className="flex flex-1 flex-col items-center justify-center gap-1 overflow-y-auto px-6 py-4 text-center">
          <GitCommitHorizontal size={28} strokeWidth={1.5} className="mb-1 text-neutral-700" aria-hidden />
          <p className="text-sm text-neutral-300">No local changes</p>
          <p className="max-w-xs text-xs text-neutral-600">
            There are no uncommitted changes in this repository. Edits made here, in a terminal or by an
            agent show up as they happen.
          </p>
        </div>
        {stashSection}
      </div>
    );
  }

  return (
    <div ref={setRowRef} className="flex min-h-0 flex-1 bg-neutral-950">
      {/* Left column: changed-files list + commit box (full width on mobile).
          Keeps its border-box border-r; the zero-footprint ResizeHandle seam
          below paints only on hover/drag. */}
      <div
        className={cn(
          // Scrolls as a whole when the list's floor, the stash strip and the
          // commit box outgrow a short pane (a phone held sideways).
          "min-h-0 flex-col overflow-y-auto border-r border-neutral-800",
          split ? "flex shrink-0" : selectedPath ? "hidden" : "flex w-full"
        )}
        // Inline style beats the mobile w-full class, so gate it to desktop. The
        // maxWidth guard keeps the diff pane (and divider) reachable on a narrow row.
        style={
          split
            ? { width: listWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }
            : undefined
        }
      >
        <div className={cn("flex min-h-[7.5rem] flex-1 flex-col", LONG_PRESS_SURFACE)} {...longPress}>
          <FileStatusList
            files={files}
            selectedPath={selectedPath}
            onSelect={setSelectedPath}
            checked={checked}
            onToggle={toggle}
            onToggleAll={toggleAll}
            rowAction={(file) => (
              <button
                type="button"
                aria-label={`Show actions for ${file.path}`}
                onClick={(e) => {
                  // Touch has no right-click: this opens the same actions menu,
                  // anchored under the button. Stop the row's select handler.
                  e.stopPropagation();
                  const r = e.currentTarget.getBoundingClientRect();
                  setMenu({ x: r.right, y: r.bottom + 4, file });
                }}
                className={cn(
                  "flex h-6 w-6 shrink-0 items-center justify-center rounded text-neutral-500 coarse:-my-1 coarse:h-10 coarse:w-10",
                  "transition-[color,background-color,opacity] hover:bg-neutral-700/60 hover:text-neutral-200",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
                  // Always reachable where nothing can hover (phones, tablets); with
                  // a mouse it shows for the hovered, focused or selected row,
                  // keeping the list uncluttered.
                  file.path === selectedPath
                    ? "opacity-100"
                    : "opacity-100 can-hover:opacity-0 can-hover:group-hover:opacity-100 can-hover:group-focus-visible:opacity-100 can-hover:focus-visible:opacity-100"
                )}
              >
                <MoreVertical size={14} />
              </button>
            )}
          />
        </div>

        {stashSection}

        <div className="shrink-0 space-y-2 border-t border-neutral-800 p-2.5">
          <Input
            placeholder={suggestion || "Summary (required)"}
            aria-label="Commit summary"
            value={summary}
            onChange={(e) => setSummary(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void commit();
            }}
          />
          <textarea
            placeholder="Description"
            aria-label="Commit description"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void commit();
            }}
            rows={3}
            className={cn(
              // 16px on a phone (iOS zooms into smaller fields); two rows on a
              // phone (the changed files keep the room) and when one held
              // sideways leaves little height.
              "w-full resize-none rounded-md border border-neutral-700 bg-neutral-900 px-2.5 py-1.5 text-sm max-sm:h-[4.25rem] max-sm:text-base",
              "text-neutral-100 placeholder:text-neutral-500 transition-colors short:h-14",
              "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
            )}
          />
          <Button
            className="w-full min-w-0"
            disabled={!canCommit}
            title={checked.size === 0 ? "Tick at least one file to commit" : "Commit (Ctrl+Enter / ⌘↩)"}
            onClick={() => void commit()}
          >
            {committing ? (
              <Loader2 size={14} className="shrink-0 animate-spin motion-reduce:animate-none" aria-hidden />
            ) : (
              <GitCommitHorizontal size={14} className="shrink-0" aria-hidden />
            )}
            <span className="min-w-0 truncate">
              {committing ? "Committing…" : `Commit to ${branch ?? "HEAD"}`}
            </span>
          </Button>
        </div>
      </div>

      {/* Draggable seam between the list and the diff (desktop only). */}
      <ResizeHandle
        orientation="vertical"
        className={split ? undefined : "hidden"}
        aria-label="Resize changed-files list"
        // Disabled when stacked (display:none but still mounted).
        disabled={!split}
        getCurrent={() =>
          useAppStore.getState().paneSizesByProject[projectPath]?.gitChanges ?? PANE_DEFAULTS.gitChanges
        }
        clamp={(px) => clampPaneWidth(px, rowRef.current)}
        onResize={(px) => setPaneSize(projectPath, "gitChanges", px, false)}
        onCommit={(px) => setPaneSize(projectPath, "gitChanges", px)}
        onReset={() => resetPaneSize(projectPath, "gitChanges")}
      />

      {/* Diff of the selected file (full width on mobile when a file is open). */}
      <div className={cn("min-w-0 flex-1 flex-col", split || selectedPath ? "flex" : "hidden")}>
        {selectedPath ? (
          <>
            <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-neutral-800 px-2 coarse:h-11 coarse:px-1">
              <button
                type="button"
                aria-label="Back to changes"
                title="Back to changes"
                onClick={() => setSelectedPath(null)}
                className={cn(
                  "flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors",
                  split && "hidden",
                  "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700 coarse:h-10 coarse:w-10",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
                )}
              >
                <ArrowLeft size={16} />
              </button>
              <PathLabel path={selectedPath} className="flex-1 text-xs coarse:text-sm" />
              {selectedFile && (
                <button
                  type="button"
                  aria-label={`Show actions for ${selectedFile.path}`}
                  title="More actions"
                  onClick={(e) => {
                    const r = e.currentTarget.getBoundingClientRect();
                    setMenu({ x: r.right, y: r.bottom + 4, file: selectedFile });
                  }}
                  className={cn(
                    "ml-auto flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors",
                    split && "hidden",
                    "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700 coarse:h-10 coarse:w-10",
                    "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
                  )}
                >
                  <MoreVertical size={15} />
                </button>
              )}
            </div>
            <DiffView diff={diff} binary={diffBinary} loading={diffLoading} emptyLabel="No changes" />
          </>
        ) : (
          <div className="flex flex-1 items-center justify-center px-6 text-center text-sm text-neutral-600">
            Select a file to view its diff
          </div>
        )}
      </div>

      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          title={menu.file.path}
          items={
            [
              {
                label: "Copy path",
                icon: <Copy size={14} />,
                onClick: () => void copyText(menu.file.path)
              },
              {
                label: "Discard changes…",
                icon: <Undo2 size={14} />,
                danger: true,
                onClick: () => setDiscarding(menu.file)
              }
            ] satisfies ContextMenuItem[]
          }
          onClose={() => setMenu(null)}
        />
      )}
      {/* Discard reverts the file to HEAD — index AND worktree — so say so: a
          staged change is thrown away too, and an untracked file is deleted. */}
      <ConfirmDialog
        open={discarding !== null}
        title="Discard changes?"
        confirmLabel="Discard"
        message={
          discarding ? (
            <>
              Discard changes to <code className="text-neutral-300">{discarding.path}</code>?{" "}
              {discarding.status === "untracked"
                ? "It will be deleted."
                : "Staged and unstaged changes are both discarded."}{" "}
              This cannot be undone.
            </>
          ) : (
            ""
          )
        }
        onConfirm={() => {
          const file = discarding;
          setDiscarding(null);
          if (file) void discard(file);
        }}
        onCancel={() => setDiscarding(null)}
      />
    </div>
  );
};
