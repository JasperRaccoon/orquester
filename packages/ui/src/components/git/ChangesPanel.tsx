import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowDown, ArrowLeft, ArrowUp, Check, Copy, GitCommitHorizontal, Loader2, MoreVertical, Undo2 } from "lucide-react";
import type { GitFileChange, GitStatusResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { EmptyState } from "../main/EmptyState";
import { PANE_BAR, PANE_BAR_LINE } from "../files/pane-bar";
import { Button, ConfirmDialog, ContextMenu, IconButton, ResizeHandle, SkeletonRows, type ContextMenuItem } from "../ui";
import { DiffNote, DiffView } from "./DiffView";
import { fileSection } from "./git-diff";
import { FileStatusList, PathLabel } from "./FileStatusList";
import { StashSection } from "./StashSection";
import { LineCounts, StatusMark } from "./StatusMark";
import { countOf, nextSync, type SyncOp } from "./sync";
import { MAX_WORKING_DIFF_BYTES, useLineCounts } from "./use-line-counts";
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
  /** The remote or branch op in flight, if any. */
  syncing: string | null;
  /** A clean tree's next step: push what was committed, pull what is new. */
  onSync: (op: SyncOp) => void;
}

/** A summary past this is cut by most git tools; the count shows once it gets near. */
const SUMMARY_LENGTH = 72;

interface ShownDiff {
  path: string;
  diff: string;
  binary: boolean;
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
 * triggers a status refresh. Discard lives in a row's menu, behind a confirm.
 */
export const ChangesPanel: React.FC<ChangesPanelProps> = ({
  projectPath,
  status,
  onChanged,
  reloadToken,
  onError,
  syncing,
  onSync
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
  // Kept with the path it belongs to: until another file's diff arrives the pane
  // is loading, and the same file read again swaps in place, scroll and all.
  const [shown, setShown] = useState<ShownDiff | null>(null);
  const [summary, setSummary] = useState("");
  const [description, setDescription] = useState("");
  const [committing, setCommitting] = useState(false);
  // The last commit made here, said until the next one is being written.
  const [committed, setCommitted] = useState<string | null>(null);
  const descriptionRef = useRef<HTMLTextAreaElement>(null);
  const summaryRef = useRef<HTMLTextAreaElement>(null);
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
    return file ? `${file.path}|${file.status}|${file.staged}|${file.unstaged}` : "";
  }, [files, selectedPath]);

  const selectedFile = files.find((f) => f.path === selectedPath);

  // Fetch the selected file's diff: prefer unstaged changes, fall back to staged.
  useEffect(() => {
    if (!selectedPath) {
      setShown(null);
      return;
    }
    const file = files.find((f) => f.path === selectedPath);
    const staged = file ? !file.unstaged && file.staged : false;
    let active = true;
    const read =
      file?.status === "conflicted"
        ? // Git's own diff of a conflict compares three versions at once. Against the
          // last commit it reads like any other, with the markers to edit out in it.
          api
            .gitWorkingDiff(projectPath, MAX_WORKING_DIFF_BYTES)
            .then((res) => {
              const diff = fileSection(res.diff, selectedPath);
              // Past the size cap the file is not in there: git's own diff of it, then.
              return diff ? { diff, binary: false } : api.gitDiff(projectPath, selectedPath, { staged });
            })
        : api.gitDiff(projectPath, selectedPath, { staged });
    read
      .then((res) => active && setShown({ path: selectedPath, diff: res.diff, binary: res.binary }))
      .catch(() => active && setShown({ path: selectedPath, diff: "", binary: false }));
    return () => {
      active = false;
    };
    // Deps use `selectedSignature` (path + staged/unstaged flags) rather than the
    // whole `files` array: a 3s poll returns a fresh `files` reference every tick,
    // but the signature only changes when the selected file's state actually does.
    // `reloadToken` is a real change on disk: the file open here may be the one.
  }, [api, projectPath, selectedPath, selectedSignature, reloadToken]);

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

  // Ticked, then edited again: ticking it once more adds the newer edits.
  const partial = useMemo(
    () => new Set(files.filter((f) => f.staged && f.unstaged && f.status !== "conflicted" && checked.has(f.path)).map((f) => f.path)),
    [files, checked]
  );
  const counts = useLineCounts(projectPath, files, reloadToken);
  const toggle = (path: string) => void stage([path], !checked.has(path) || partial.has(path));
  const toggleAll = () => {
    const allChecked = files.length > 0 && files.every((f) => checked.has(f.path) && !partial.has(f.path));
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
  const conflicts = files.filter((f) => f.status === "conflicted").length;
  const canCommit = effectiveSummary.length > 0 && checked.size > 0 && conflicts === 0 && !committing;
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
      setCommitted(effectiveSummary);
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
      <div className="min-h-0 flex-1 px-2">
        <SkeletonRows rows={5} icon={false} label="Reading changes" />
      </div>
    );
  }

  // No working changes: what was committed is the next thing to deal with. The
  // stash strip stays mounted below, an empty tree is exactly when you want to
  // restore one.
  if (files.length === 0) {
    const next = nextSync(status);
    return (
      <div className="flex min-h-0 flex-1 flex-col">
        <div className="min-h-0 flex-1">
          <EmptyState
            icon={committed ? <Check size={28} strokeWidth={1.75} className="text-ok" /> : <GitCommitHorizontal size={28} strokeWidth={1.5} />}
            title={committed ? "Committed" : "No local changes"}
            description={
              committed
                ? `“${committed}” is on ${branch ?? "HEAD"}.${next.op === "push" ? ` ${countOf(status.ahead, "commit")} not pushed yet.` : ""}`
                : next.op === "push"
                  ? `Everything is committed. ${countOf(status.ahead, "commit")} on ${branch ?? "this branch"} not pushed yet.`
                  : next.op === "pull"
                    ? `Everything is committed. ${status.upstream} has ${countOf(status.behind, "new commit")}.`
                    : "Everything is committed. Edits made here, in a terminal or by an agent show up as they happen."
            }
            action={
              next.op !== "fetch" && (
                <Button disabled={syncing !== null} onClick={() => onSync(next.op)}>
                  {syncing === next.op ? (
                    <Loader2 size={14} className="animate-spin motion-reduce:animate-none" aria-hidden />
                  ) : next.op === "push" ? (
                    <ArrowUp size={15} aria-hidden />
                  ) : (
                    <ArrowDown size={15} aria-hidden />
                  )}
                  {next.label}
                </Button>
              )
            }
          />
        </div>
        {stashSection}
      </div>
    );
  }

  const ticked = checked.size;
  const commitLabel = committing
    ? "Committing…"
    : conflicts > 0
      ? `Resolve ${countOf(conflicts, "conflict")} to commit`
      : ticked === 0
        ? "Tick files to commit"
        : `Commit ${countOf(ticked, "file")} to ${branch ?? "HEAD"}`;
  // Only the words are missing: the button leads to them instead of going dead.
  const needsSummary = !committing && conflicts === 0 && ticked > 0 && !effectiveSummary;
  const selectedCount = selectedPath ? counts.get(selectedPath) : undefined;
  const openMenu = (file: GitFileChange, at: HTMLElement) => {
    const r = at.getBoundingClientRect();
    setMenu({ x: r.right, y: r.bottom + 4, file });
  };
  const commitOnEnter = (e: React.KeyboardEvent) => {
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void commit();
  };

  return (
    <div ref={setRowRef} className="flex min-h-0 flex-1 border-t border-neutral-800/80">
      {/* Left column: changed-files list + commit box (full width on mobile).
          Keeps its border-box border-r; the zero-footprint ResizeHandle seam
          below paints only on hover/drag. */}
      <div
        className={cn(
          // Scrolls as a whole when the list's floor, the stash strip and the
          // commit box outgrow a short pane (a phone held sideways, a grid cell).
          "min-h-0 flex-col overflow-y-auto [container-type:size]",
          split ? "flex shrink-0 border-r border-neutral-800/80" : selectedPath ? "hidden" : "flex w-full"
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
            partial={partial}
            counts={counts}
            onToggle={toggle}
            onToggleAll={toggleAll}
            rowAction={(file) => (
              // Touch has no right-click: this opens the same actions menu,
              // anchored under the button. Stops the row's select handler.
              <IconButton
                label={`Show actions for ${file.path}`}
                title="More actions"
                onClick={(e) => {
                  e.stopPropagation();
                  openMenu(file, e.currentTarget);
                }}
                className={cn(
                  "-mr-1 h-6 w-6 can-hover:enabled:hover:bg-neutral-700/70 coarse:h-10 coarse:w-9",
                  // Always there where nothing can hover (phones, tablets); with a
                  // mouse, on the hovered, focused or selected row.
                  file.path !== selectedPath && "can-hover:hidden can-hover:group-focus-within:inline-flex can-hover:group-hover:inline-flex"
                )}
              >
                <MoreVertical size={14} />
              </IconButton>
            )}
          />
        </div>

        {stashSection}

        <div className="shrink-0 space-y-2 px-2 pb-2">
          {committed && !summary && (
            <p role="status" className="flex animate-rise items-center gap-1.5 px-1 text-xs text-neutral-400 motion-reduce:animate-none">
              <Check size={13} className="shrink-0 text-ok" aria-hidden />
              <span className="truncate" title={committed}>
                Committed “{committed}”
              </span>
            </p>
          )}
          {/* One field: the summary on its first line, the rest of the message under it. */}
          <div
            className={cn(
              "group/message rounded-lg border border-neutral-700/80 bg-neutral-900/60 transition-[border-color,box-shadow] duration-150",
              "focus-within:border-accent focus-within:ring-[3px] focus-within:ring-accent-solid/25"
            )}
          >
            <div className="flex items-end">
              {/* Grows with its text (one line where `field-sizing` is unknown): a
                  summary longer than the column stays readable whole. */}
              <textarea
                ref={summaryRef}
                rows={1}
                placeholder={suggestion || "Summary"}
                aria-label="Commit summary"
                value={summary}
                onChange={(e) => setSummary(e.target.value.replace(/\s*\n\s*/g, " "))}
                onKeyDown={(e) => {
                  if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
                  e.preventDefault();
                  if (e.metaKey || e.ctrlKey) void commit();
                  else descriptionRef.current?.focus();
                }}
                className="block max-h-24 min-h-8 w-full min-w-0 flex-1 resize-none py-1.5 [field-sizing:content] bg-transparent px-2.5 text-ui font-medium text-neutral-100 placeholder:font-normal placeholder:text-neutral-500 focus:outline-none max-sm:text-base coarse:min-h-10 coarse:py-2"
              />
              {summary.length > SUMMARY_LENGTH - 20 && (
                <span
                  className={cn("shrink-0 pb-2 pr-2.5 text-micro tabular-nums", summary.length > SUMMARY_LENGTH ? "text-warn" : "text-neutral-500")}
                  title={`Most git tools cut a summary after ${SUMMARY_LENGTH} characters`}
                >
                  {SUMMARY_LENGTH - summary.length}
                </span>
              )}
            </div>
            <textarea
              ref={descriptionRef}
              placeholder="Description"
              aria-label="Commit description"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              onKeyDown={commitOnEnter}
              rows={3}
              className={cn(
                // 16px on a phone (iOS zooms into smaller fields); two rows on a
                // phone (the changed files keep the room) and when one held
                // sideways leaves little height.
                "block w-full resize-none bg-transparent px-2.5 pb-2 text-ui text-neutral-200 max-sm:h-[3.25rem] max-sm:text-base",
                "placeholder:text-neutral-500 focus:outline-none short:h-10",
                // A short pane keeps its room for the files until the message is being written.
                !description &&
                  "[@container(max-height:26rem)]:hidden [@container(max-height:26rem)]:group-focus-within/message:block"
              )}
            />
          </div>
          <Button
            className="w-full min-w-0"
            variant={canCommit || committing ? "default" : "secondary"}
            disabled={!canCommit && !needsSummary}
            title={
              needsSummary
                ? "Write a summary first"
                : conflicts > 0
                  ? "Git refuses a commit while files have conflicts"
                  : ticked === 0
                    ? "Tick at least one file to commit"
                    : "Commit (Ctrl+Enter / ⌘↩)"
            }
            onClick={() => (needsSummary ? summaryRef.current?.focus() : void commit())}
          >
            {committing ? (
              <Loader2 size={14} className="shrink-0 animate-spin motion-reduce:animate-none" aria-hidden />
            ) : (
              <GitCommitHorizontal size={15} className="shrink-0" aria-hidden />
            )}
            <span className="min-w-0 truncate tabular-nums">{commitLabel}</span>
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
            <div className={cn(PANE_BAR, PANE_BAR_LINE, "gap-2 pr-1.5", split ? "pl-3" : "pl-1")}>
              {!split && (
                <IconButton label="Back to changes" onClick={() => setSelectedPath(null)}>
                  <ArrowLeft size={16} />
                </IconButton>
              )}
              {selectedFile && <StatusMark status={selectedFile.status} />}
              <PathLabel path={selectedPath} className="flex-1 text-ui" nameClassName="font-medium text-neutral-100" />
              {selectedCount && <LineCounts additions={selectedCount.additions} deletions={selectedCount.deletions} />}
              {selectedFile && (
                <IconButton
                  label={`Show actions for ${selectedFile.path}`}
                  title="More actions"
                  onClick={(e) => openMenu(selectedFile, e.currentTarget)}
                >
                  <MoreVertical size={15} />
                </IconButton>
              )}
            </div>
            <DiffView
              diff={shown?.diff ?? ""}
              path={selectedPath}
              binary={shown?.binary}
              loading={shown?.path !== selectedPath}
              emptyLabel={selectedPath.endsWith("/")
                  ? "A new folder. Tick it to commit everything inside."
                  : selectedFile?.status === "untracked"
                    ? "This file is empty"
                    : "No changes to its lines"}
            />
          </>
        ) : (
          <DiffNote title="Pick a file to read what changed" />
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
              Discard changes to <code className="font-mono text-neutral-200">{discarding.path}</code>?{" "}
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
