import React, { useEffect, useRef, useState } from "react";
import { ChevronRight, ClipboardCopy, ImageIcon, KeyRound, Pencil, Plus, RotateCcw } from "lucide-react";
import { normalizeRepoLabel, repoLabelProblem } from "@orquester/api";
import { cn } from "../../lib/cn";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import { copyText } from "../../lib/clipboard";
import { ApiError } from "../../lib/api-client";
import { useApi } from "../../context/orquester-context";
import { useRepoIdentity } from "../../lib/repo-identities/hooks";
import { setRepoLabel } from "../../lib/repo-identities/store";
import { setRepoGroupCollapsed } from "../../lib/collapsed-repo-groups";
import { useSecretFilesEnabled, useSecretVault } from "../../lib/secret-files/hooks";
import type { RepoProjectGroup } from "../../lib/repo-groups";
import { RepoIcon } from "../repo/RepoIcon";
import { RepoIconDialog } from "../repo/RepoIconDialog";
import { lazyDialog, lazyNamed } from "../ui/lazy";
import { repoSecretCount } from "../secret-files/drift.logic";
import { ContextMenu, Input, type ContextMenuItem } from "../ui";
import { Badge } from "../ui/badge";
import { Count, ROW, ROW_BUTTON, ROW_ICON, ROW_IDLE, ROW_ROOM_COUNTED, ROW_TRAILING, RowAction, RowActions, RowActionsButton } from "./parts";
import { Unfold } from "./unfold";

// Loads with its first opening.
const SecretFilesDialog = lazyDialog(lazyNamed(() => import("../secret-files/SecretFilesDialog"), "SecretFilesDialog"));

/** The daemon's wording when it sent one. */
function describeError(err: unknown, fallback: string): string {
  if (err instanceof ApiError) return err.serverMessage ?? fallback;
  return err instanceof Error ? err.message : fallback;
}

/**
 * Inline label editor, like `NewItemInput`: Enter or leaving the field saves,
 * Escape cancels. A blank value goes back to the default label. A problem
 * keeps the field open with the reason under it.
 */
const RepoLabelInput: React.FC<{
  repoKey: string;
  initialValue: string;
  defaultLabel: string;
  onSave: (label: string | null) => Promise<void>;
  onDone: () => void;
}> = ({ repoKey, initialValue, defaultLabel, onSave, onDone }) => {
  const [value, setValue] = useState(initialValue);
  const [problem, setProblem] = useState<string | null>(null);
  // Enter, then the blur of the field going away, must save once.
  const settled = useRef(false);

  const finish = () => {
    settled.current = true;
    onDone();
  };

  const submit = async () => {
    if (settled.current) return;
    const label = normalizeRepoLabel(value);
    const reason = label === null ? null : repoLabelProblem(label);
    if (reason) {
      setProblem(reason);
      return;
    }
    // The default spelled out is no custom label at all.
    const next = label === null || label === defaultLabel ? null : label;
    if ((next ?? defaultLabel) === initialValue) {
      finish();
      return;
    }
    settled.current = true;
    try {
      await onSave(next);
      onDone();
    } catch (err) {
      settled.current = false;
      setProblem(describeError(err, "Could not rename the repo."));
    }
  };

  return (
    <div className="py-1 pl-2 pr-0.5">
      <div className="flex items-center gap-2">
        <RepoIcon repoKey={repoKey} size={16} />
        <Input
          autoFocus
          aria-label="Repo label"
          aria-invalid={problem !== null}
          value={value}
          placeholder={defaultLabel}
          onChange={(event) => {
            setValue(event.target.value);
            setProblem(null);
          }}
          onBlur={() => void submit()}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              event.preventDefault();
              void submit();
            } else if (event.key === "Escape") {
              event.preventDefault();
              finish();
            }
          }}
        />
      </div>
      {problem && <p role="alert" className="px-1 pt-1 text-micro text-danger [overflow-wrap:anywhere]">{problem}</p>}
    </div>
  );
};

/**
 * One repo group inside the open workspace (spec 2026-10-18 §1, §3): a header
 * — chevron, repo icon, label, count, "+" (a fresh clone) and a ⋯ menu that
 * right-click also opens — and, unless collapsed, its project rows. With the
 * Secret files plugin on, the menu opens the repo's "Secret files…" dialog and
 * an amber key count flags clones needing attention or new candidate files.
 */
export const RepoGroupSection: React.FC<{
  /** The workspace whose projects the group lists (the secret-files vault's scope). */
  workspace: string;
  group: RepoProjectGroup;
  /** Start a fresh clone of this repo; absent when there is no clone URL. */
  onClone?: () => void;
  children: React.ReactNode;
}> = ({ workspace, group, onClone, children }) => {
  const api = useApi();
  const customLabel = useRepoIdentity(group.repoKey)?.label;
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // Right-click, or a long press on a touch screen (iOS fires no `contextmenu`).
  const press = useLongPress((point) => setMenu(point));
  const [renaming, setRenaming] = useState(false);
  const [iconOpen, setIconOpen] = useState(false);
  const [secretsOpen, setSecretsOpen] = useState(false);
  const secretsOn = useSecretFilesEnabled();
  // The plugin turning off closes the dialog for good: turning it back on doesn't reopen it.
  useEffect(() => {
    if (!secretsOn) setSecretsOpen(false);
  }, [secretsOn]);
  const secretCount = repoSecretCount(secretsOn, useSecretVault(workspace, group.repoKey));
  const [error, setError] = useState<string | null>(null);
  const expanded = !group.collapsed;

  const saveLabel = (label: string | null) => setRepoLabel(api, group.repoKey, label);

  const menuItems: ContextMenuItem[] = [
    { label: "Change icon…", icon: <ImageIcon size={13} />, onClick: () => setIconOpen(true) },
    {
      label: "Rename label…",
      icon: <Pencil size={13} />,
      onClick: () => {
        setError(null);
        setRenaming(true);
      }
    },
    { label: "Copy repo id", icon: <ClipboardCopy size={13} />, onClick: () => void copyText(group.repoKey) },
    ...(secretsOn ? [{ label: "Secret files…", icon: <KeyRound size={13} />, onClick: () => setSecretsOpen(true) }] : []),
    ...(customLabel !== undefined
      ? [
          {
            label: "Reset label",
            icon: <RotateCcw size={13} />,
            onClick: () => {
              setError(null);
              saveLabel(null).catch((err: unknown) => setError(describeError(err, "Could not reset the label.")));
            }
          }
        ]
      : [])
  ];

  return (
    <div role="group" aria-label={group.label}>
      {renaming ? (
        <RepoLabelInput
          repoKey={group.repoKey}
          initialValue={group.label}
          defaultLabel={group.defaultLabel}
          onSave={saveLabel}
          onDone={() => setRenaming(false)}
        />
      ) : (
        <div {...press} className={cn(ROW, LONG_PRESS_SURFACE, ROW_IDLE)}>
          <button
            type="button"
            aria-expanded={expanded}
            title={group.repoKey}
            // A search or the open project holds the group open; the click has nothing to change.
            onClick={() => {
              if (!group.pinnedOpen) setRepoGroupCollapsed(group.repoKey, expanded);
            }}
            className={cn(ROW_BUTTON, onClone ? "can-hover:group-hover:pr-9" : ROW_ROOM_COUNTED, "h-8 coarse:h-11")}
          >
            <span className={ROW_ICON}>
              <RepoIcon repoKey={group.repoKey} size={16} />
            </span>
            <span className="flex min-w-0 flex-1 items-center gap-1">
              <span className="min-w-0 truncate">{group.label}</span>
              <ChevronRight
                size={12}
                aria-hidden
                className={cn(
                  "shrink-0 text-neutral-500 transition-[transform,opacity] duration-200 ease-out-expo motion-reduce:transition-none",
                  expanded && "rotate-90",
                  group.pinnedOpen && "opacity-40"
                )}
              />
            </span>
            {secretCount && (
              <Badge tone="warn" title={secretCount.title} className={ROW_TRAILING}>
                <KeyRound size={11} aria-hidden />
                {secretCount.count}
              </Badge>
            )}
            <Count className={ROW_TRAILING}>{group.projects.length}</Count>
          </button>
          <RowActions>
            {onClone && (
              <RowAction label={`New clone of ${group.label}`} onClick={() => onClone()}>
                <Plus size={15} aria-hidden />
              </RowAction>
            )}
            <RowActionsButton label={`Actions for ${group.label}`} onOpen={setMenu} />
          </RowActions>
        </div>
      )}
      {error && <p role="alert" className="px-2 pt-0.5 text-micro text-danger [overflow-wrap:anywhere]">{error}</p>}

      <Unfold
        open={expanded}
        className="relative space-y-px pb-1 pl-[1.625rem] before:absolute before:bottom-1 before:left-4 before:top-0.5 before:w-px before:bg-neutral-800"
      >
        {children}
      </Unfold>

      {menu && <ContextMenu x={menu.x} y={menu.y} items={menuItems} onClose={() => setMenu(null)} title={group.label} />}
      <RepoIconDialog
        open={iconOpen}
        repoKey={group.repoKey}
        repoLabel={group.label}
        onClose={() => setIconOpen(false)}
      />
      {secretsOn && (
        <SecretFilesDialog
          open={secretsOn && secretsOpen}
          workspace={workspace}
          repoKey={group.repoKey}
          repoLabel={group.label}
          onClose={() => setSecretsOpen(false)}
        />
      )}
    </div>
  );
};
