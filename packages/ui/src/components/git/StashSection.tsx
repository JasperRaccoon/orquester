import React, { useCallback, useEffect, useState } from "react";
import { Archive, ChevronRight, Trash2 } from "lucide-react";
import { relativeTime } from "../../lib/relative-time";
import type { GitStashEntry } from "@orquester/api";
import { cn } from "../../lib/cn";
import { ApiError } from "../../lib/api-client";
import { isComposingKey } from "../../lib/ime";
import { Button, ConfirmDialog, IconButton, Input } from "../ui";
import { useApi } from "../../context/orquester-context";

interface StashSectionProps {
  projectPath: string;
  /** True when there is something in the working tree worth stashing. */
  hasChanges: boolean;
  /** Bumped by the panel after anything that can change the stash list / working tree. */
  reloadToken: number;
  /** Marks a read of the list as in flight, until the returned function is called. */
  startRead: () => () => void;
  /** Report a finished mutation so the panel re-reads status + bumps the token. */
  onChanged: () => void;
  /** Surface a failed stash op (nothing to stash, conflicting pop, …) — the
   *  panel formats it (it owns the daemon-message extraction). */
  onError: (error: unknown) => void;
}

/**
 * The stash strip at the bottom of the Changes panel: a collapsible list of
 * `git stash list` entries with apply/pop/drop, plus a create box that stashes
 * the current working tree (untracked files included). Collapsed by default, and
 * not there at all while there is nothing stashed and nothing to stash.
 */
export const StashSection: React.FC<StashSectionProps> = ({
  projectPath,
  hasChanges,
  reloadToken,
  startRead,
  onChanged,
  onError
}) => {
  const api = useApi();
  const [stashes, setStashes] = useState<GitStashEntry[]>([]);
  const [open, setOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  // The stash whose Drop is awaiting confirmation.
  const [dropping, setDropping] = useState<GitStashEntry | null>(null);
  // Local reload ticket, bumped on top of the panel's `reloadToken` when the
  // daemon rejects an op as stale (409) — the list is re-read immediately rather
  // than waiting for the parent's next reconcile.
  const [localToken, setLocalToken] = useState(0);

  useEffect(() => {
    let active = true;
    const endRead = startRead();
    api
      .gitStashes(projectPath)
      .then((entries) => active && setStashes(entries))
      .catch(() => {
        /* the stashes are still there: keep the list read last */
      })
      .finally(endRead);
    return () => {
      active = false;
      endRead();
    };
  }, [api, projectPath, reloadToken, localToken, startRead]);

  const run = useCallback(
    async (op: () => Promise<unknown>) => {
      setBusy(true);
      try {
        await op();
      } catch (error) {
        // 409 = the daemon found a different stash at that position, i.e. this
        // list is stale (another client, or a terminal). Re-read it instead of
        // just reporting; the row the user clicked no longer means what it said.
        if (error instanceof ApiError && error.status === 409) {
          setLocalToken((v) => v + 1);
        }
        onError(error);
      } finally {
        setBusy(false);
        onChanged();
      }
    },
    [onChanged, onError]
  );

  const create = () =>
    void run(async () => {
      await api.gitStashCreate({
        path: projectPath,
        message: message.trim() || undefined,
        includeUntracked: true
      });
      setMessage("");
      setCreating(false);
      setOpen(true);
    });

  if (stashes.length === 0 && !hasChanges) return null;

  return (
    <div className="shrink-0 px-1.5 pb-1">
      <div className="flex h-8 items-center gap-1 coarse:h-11">
        {stashes.length > 0 ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((v) => !v)}
            className={cn(
              "flex h-7 min-w-0 flex-1 items-center gap-1 rounded-md pl-1 pr-2 text-left text-xs font-medium text-neutral-400 coarse:h-10",
              "transition-colors duration-150 can-hover:hover:text-neutral-100",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
            )}
          >
            <ChevronRight
              size={14}
              aria-hidden
              className={cn("shrink-0 transition-transform duration-200 ease-out-expo motion-reduce:transition-none", open && "rotate-90")}
            />
            <span>Stashes</span>
            <span className="tabular-nums text-neutral-500">{stashes.length}</span>
          </button>
        ) : (
          <span className="flex-1" />
        )}
        {hasChanges && (
          <Button
            size="sm"
            variant="ghost"
            disabled={busy}
            title="Put every change aside, new files included, and bring them back later"
            aria-expanded={creating}
            className="shrink-0 px-2 text-neutral-400"
            onClick={() => setCreating((v) => !v)}
          >
            <Archive size={13} aria-hidden />
            Stash all
          </Button>
        )}
      </div>

      {creating && hasChanges && (
        <div className="flex items-center gap-1.5 px-1 pb-2 pt-0.5 animate-fade-in motion-reduce:animate-none">
          <Input
            autoFocus
            aria-label="Stash message"
            placeholder="Name it (optional)"
            value={message}
            onChange={(e) => setMessage(e.target.value)}
            onKeyDown={(e) => {
              if (isComposingKey(e)) return;
              if (e.key === "Enter") create();
              if (e.key === "Escape") setCreating(false);
            }}
          />
          <Button variant="secondary" disabled={busy} onClick={create} className="shrink-0">
            Stash
          </Button>
        </div>
      )}

      {open && stashes.length > 0 && (
        <div className="max-h-44 overflow-auto pb-1 animate-fade-in motion-reduce:animate-none short:max-h-28">
          {stashes.map((stash) => (
              <StashRow
                key={`${stash.index}-${stash.sha}`}
                stash={stash}
                busy={busy}
                onApply={() =>
                  void run(() =>
                    api.gitStashApply({ path: projectPath, index: stash.index, sha: stash.sha })
                  )
                }
                onPop={() =>
                  void run(() =>
                    api.gitStashPop({ path: projectPath, index: stash.index, sha: stash.sha })
                  )
                }
                onDrop={() => setDropping(stash)}
              />
          ))}
        </div>
      )}
      <ConfirmDialog
        open={dropping !== null}
        title="Drop stash?"
        confirmLabel="Drop"
        message={
          dropping ? (
            <>
              Drop stash <code className="text-neutral-300">{dropping.message || `stash@{${dropping.index}}`}</code>? This
              cannot be undone.
            </>
          ) : (
            ""
          )
        }
        onConfirm={() => {
          const stash = dropping;
          setDropping(null);
          if (stash) {
            void run(() => api.gitStashDrop({ path: projectPath, index: stash.index, sha: stash.sha }));
          }
        }}
        onCancel={() => setDropping(null)}
      />
    </div>
  );
};

const StashRow: React.FC<{
  stash: GitStashEntry;
  busy: boolean;
  onApply: () => void;
  onPop: () => void;
  onDrop: () => void;
}> = ({ stash, busy, onApply, onPop, onDrop }) => (
  <div className="group flex min-h-10 items-center gap-2 rounded-md py-1 pl-6 pr-1 can-hover:hover:bg-neutral-900">
    <div className="min-w-0 flex-1">
      <div className="truncate text-ui text-neutral-200" title={stash.message}>
        {stash.message || `stash@{${stash.index}}`}
      </div>
      <div className="truncate text-micro text-neutral-400">
        {stash.branch && <span>on {stash.branch} · </span>}
        <span title={new Date(stash.date).toLocaleString()}>{relativeTime(stash.date) || stash.sha.slice(0, 7)}</span>
      </div>
    </div>
    {/* Always shown where nothing can hover (phones, tablets); revealed on
        hover or keyboard focus with a mouse. */}
    <div className="flex shrink-0 items-center transition-opacity duration-150 can-hover:opacity-0 can-hover:group-hover:opacity-100 can-hover:focus-within:opacity-100">
      <Button size="sm" variant="ghost" disabled={busy} onClick={onApply} title="Bring these changes back and keep the stash" className="px-2">
        Apply
      </Button>
      <Button size="sm" variant="ghost" disabled={busy} onClick={onPop} title="Bring these changes back and remove the stash" className="px-2">
        Pop
      </Button>
      <span aria-hidden className="mx-1 h-4 w-px bg-neutral-800" />
      <IconButton
        label={`Drop stash ${stash.message}`}
        title="Drop the stash"
        disabled={busy}
        onClick={onDrop}
        className="can-hover:enabled:hover:bg-danger-500/10 can-hover:enabled:hover:text-danger"
      >
        <Trash2 size={14} />
      </IconButton>
    </div>
  </div>
);
