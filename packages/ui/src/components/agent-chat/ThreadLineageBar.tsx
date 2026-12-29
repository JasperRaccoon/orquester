import React from "react";
import { GitFork, GitMerge, X } from "lucide-react";

import type { SessionSummary } from "@orquester/api";
import { agentAdapterLabel } from "@orquester/api/agent-chat";

import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import {
  lineageChildStatus,
  lineageChildren,
  lineageChildrenLabel,
  lineageParent,
  lineageRelationNoun,
  lineageVerb
} from "../../lib/agent-chat/lineage.logic";
import { lineageIcon } from "./LineageMark";
import { Button, Dropdown, DropdownItem, IconButton } from "../ui";

export interface LineageNotice {
  tone: "info" | "error";
  text: string;
}

/**
 * The thread's relations, over its timeline:
 * for a child, "Forked from <title>" / "Delegated by <title>" / "Opened
 * by <title>" (a chat another chat's agent opened) — the
 * title opens the parent — and "Merge back", which sends the parent the
 * fork's result (its last answer, editable first); for a parent, its forks
 * and delegated tasks, each with what it is doing, each opening its tab.
 * Also where the outcome of a fork or a merge is said. Renders nothing for a
 * thread with neither, and no notice.
 */
export function ThreadLineageBar({
  session,
  sessions,
  readDefaultMergeText,
  notice,
  onDismissNotice,
  onOpenSession,
  onMergeBack,
  onMergeAction
}: {
  session: SessionSummary;
  /** Every tab the store holds (the project's): parents and children are read from their records. */
  sessions: readonly SessionSummary[];
  /**
   * What "Merge back" offers to send: the thread's last finished answer. Read
   * when the merge composer opens, so a streamed reply re-renders nothing here.
   */
  readDefaultMergeText: () => string;
  notice: LineageNotice | null;
  onDismissNotice: () => void;
  onOpenSession: (sessionId: string) => void;
  /** Resolves once the daemon took the merge (sent or queued); rejects with its refusal. */
  onMergeBack: (text: string) => Promise<void>;
  /** Deliver now (a failed one: retry) or discard a pending merge; the view says how it went. */
  onMergeAction: (mergeId: string, action: "deliver" | "discard") => Promise<void>;
}): React.ReactElement | null {
  const lineage = session.lineage;
  const pendingMerges = session.pendingMerges ?? [];
  const [acting, setActing] = React.useState<string | null>(null);
  const act = (mergeId: string, action: "deliver" | "discard"): void => {
    if (acting !== null) return;
    setActing(mergeId);
    onMergeAction(mergeId, action)
      .catch(() => {
        /* the view says why, in the notice */
      })
      .finally(() => setActing(null));
  };
  const titleOf = (id: string): string => sessions.find((candidate) => candidate.id === id)?.title ?? "a closed chat";
  const parent = lineageParent(sessions, lineage);
  const children = React.useMemo(() => lineageChildren(sessions, session.id), [sessions, session.id]);
  const [composing, setComposing] = React.useState(false);
  const [draft, setDraft] = React.useState("");
  const [sending, setSending] = React.useState(false);

  // A thread switch closes the merge editor: it belongs to the thread it opened on.
  React.useEffect(() => {
    setComposing(false);
    setSending(false);
  }, [session.id]);

  if (!lineage && children.length === 0 && notice === null && pendingMerges.length === 0) return null;

  const openComposer = (): void => {
    setDraft(readDefaultMergeText());
    setComposing(true);
  };
  const submit = (): void => {
    const text = draft.trim();
    if (text.length === 0 || sending) return;
    setSending(true);
    onMergeBack(text)
      .then(() => setComposing(false))
      .catch(() => {
        /* the view says why, in the notice */
      })
      .finally(() => setSending(false));
  };

  const RelationIcon = lineageIcon(lineage?.relation);
  const noun = lineageRelationNoun(lineage?.relation);

  return (
    <div className="shrink-0 bg-neutral-950 px-3 pb-1 pt-2 sm:px-5 short:py-0.5" data-thread-lineage="true">
      {/* The conversation's own column: the bar starts where its text starts. */}
      <div className="ac-column ac-text flex min-h-7 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-neutral-400">
        {lineage ? (
          <span className="inline-flex min-w-0 items-center gap-1.5">
            <RelationIcon size={13} strokeWidth={1.8} className="shrink-0 text-neutral-500" aria-hidden />
            <span className="shrink-0">{lineageVerb(lineage)}</span>
            {parent ? (
              <button
                type="button"
                onClick={() => onOpenSession(parent.id)}
                className="min-w-0 truncate rounded font-medium text-neutral-200 underline decoration-neutral-700 underline-offset-[3px] transition-colors duration-150 hover:text-neutral-50 hover:decoration-current focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:py-2.5"
                title={`Open “${parent.title}”`}
              >
                {parent.title}
              </button>
            ) : (
              <span className="truncate text-neutral-500" title="That chat's tab was closed">
                a closed chat
              </span>
            )}
            {/* A continuation names the agent the conversation came from. */}
            {lineage.sourceAgent !== undefined ? (
              <span className="shrink-0 text-neutral-500" data-lineage-source-agent={lineage.sourceAgent}>
                ({agentAdapterLabel(lineage.sourceAgent)})
              </span>
            ) : null}
          </span>
        ) : null}
        {lineage && parent ? (
          <button
            type="button"
            onClick={composing ? () => setComposing(false) : openComposer}
            className={cn(
              "ac-press inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-neutral-300 coarse:h-10 coarse:px-3",
              "hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent",
              composing && "bg-neutral-800 text-neutral-100"
            )}
            aria-expanded={composing}
            title={`Send this ${noun}'s result to “${parent.title}”`}
          >
            <GitMerge size={12} strokeWidth={1.8} aria-hidden />
            Merge back
          </button>
        ) : null}
        {children.length > 0 ? (
          <Dropdown
            align="left"
            width="w-72"
            ariaLabel="Forks, delegated tasks and opened chats"
            triggerClassName="rounded-md focus:outline-none focus-visible:ring-1 focus-visible:ring-accent"
            trigger={
              <span className="inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-neutral-300 transition-colors duration-150 hover:bg-neutral-800 hover:text-neutral-100 coarse:h-10 coarse:px-3">
                <GitFork size={12} strokeWidth={1.8} aria-hidden />
                {lineageChildrenLabel(children)}
              </span>
            }
          >
            {children.map((child) => (
              <DropdownItem
                key={child.id}
                icon={React.createElement(lineageIcon(child.lineage?.relation), { size: 13, "aria-hidden": true })}
                onClick={() => onOpenSession(child.id)}
              >
                <span className="min-w-0 flex-1 truncate">{child.title}</span>
                <span className="shrink-0 text-xs text-neutral-500">{lineageChildStatus(child)}</span>
              </DropdownItem>
            ))}
          </Dropdown>
        ) : null}
        {notice ? (
          <span
            role={notice.tone === "error" ? "alert" : "status"}
            className={cn(
              "ml-auto inline-flex min-w-0 items-center gap-1",
              notice.tone === "error" ? "text-danger-300" : "text-neutral-300"
            )}
          >
            {/* No hover on touch to read a title: there the notice wraps. */}
            <span className="min-w-0 truncate no-hover:whitespace-normal no-hover:[overflow-wrap:anywhere]" title={notice.text}>
              {notice.text}
            </span>
            <IconButton label="Dismiss" onClick={onDismissNotice}>
              <X size={13} aria-hidden />
            </IconButton>
          </span>
        ) : null}
      </div>
      {pendingMerges.length > 0 ? (
        <ul className="ac-column ac-text flex flex-col gap-0.5 pb-1 text-xs" aria-label="Pending merges">
          {pendingMerges.map((merge) => {
            const outgoing = merge.childSessionId === session.id;
            const label = merge.kind === "message" ? "Message" : merge.kind === "reply" ? "Reply" : "Merge";
            const other = titleOf(outgoing ? merge.parentSessionId : merge.childSessionId);
            // Held after a stop: waiting for the user, not refused — said quietly.
            const held = merge.state === "failed" && merge.held === true;
            const failed = merge.state === "failed" && !held;
            return (
              <li
                key={merge.mergeId}
                className={cn("flex min-w-0 items-center gap-2", failed ? "text-danger-300" : "text-neutral-400")}
                data-merge-state={merge.state}
              >
                <GitMerge size={12} strokeWidth={1.8} className="shrink-0" aria-hidden />
                <span className="min-w-0 flex-1 truncate no-hover:whitespace-normal no-hover:[overflow-wrap:anywhere]" title={merge.error ?? merge.preview}>
                  {held
                    ? outgoing
                      ? `Reply to “${other}” is held: that chat was stopped`
                      : `Reply from “${other}” is held: this chat was stopped`
                    : outgoing
                      ? `${label} to “${other}”`
                      : `${label} from “${other}”`}{" "}
                  {held
                    ? null
                    : failed
                    ? `failed${merge.error ? `: ${merge.error}` : ""}`
                    : "is queued for delivery"}
                  {/* A queued merge that was refused before says why it is still waiting. */}
                  {!failed && merge.attempts > 0 && merge.error
                    ? ` (tried ${merge.attempts}×: ${merge.error})`
                    : null}
                </span>
                <button
                  type="button"
                  disabled={acting !== null}
                  onClick={() => act(merge.mergeId, "deliver")}
                  className="h-6 shrink-0 rounded-md px-2 text-neutral-200 transition-colors duration-150 hover:bg-neutral-800 hover:text-neutral-50 disabled:opacity-50 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:h-10 coarse:px-3"
                  title="Send it now: a running turn takes it as a message sent mid-turn"
                >
                  {failed ? "Retry" : "Deliver now"}
                </button>
                <button
                  type="button"
                  disabled={acting !== null}
                  onClick={() => act(merge.mergeId, "discard")}
                  className="h-6 shrink-0 rounded-md px-2 text-neutral-400 transition-colors duration-150 hover:bg-neutral-800 hover:text-neutral-100 disabled:opacity-50 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:h-10 coarse:px-3"
                >
                  Discard
                </button>
              </li>
            );
          })}
        </ul>
      ) : null}
      {composing && parent ? (
        <div className="ac-column animate-rise pb-2 pt-1 motion-reduce:animate-none">
          <label className="mb-1.5 block text-xs text-neutral-400" htmlFor={`merge-back-${session.id}`}>
            Sent to “{parent.title}” as a message from this {noun},
            queued if it is busy.
          </label>
          <textarea
            id={`merge-back-${session.id}`}
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (isComposingKey(event)) return;
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                event.preventDefault();
                submit();
              } else if (event.key === "Escape") {
                event.stopPropagation();
                setComposing(false);
              }
            }}
            rows={4}
            placeholder="What should the original conversation hear?"
            className="max-h-[min(15rem,40dvh)] w-full resize-y rounded-lg border border-neutral-800 bg-neutral-900 px-4 py-3 text-base text-neutral-100 transition-colors duration-150 placeholder:text-neutral-500 focus:border-accent focus:outline-none fine:sm:text-sm"
          />
          <div className="mt-1.5 flex items-center justify-end gap-2">
            <Button type="button" size="sm" variant="ghost" onClick={() => setComposing(false)}>
              Cancel
            </Button>
            <Button type="button" size="sm" onClick={submit} disabled={sending || draft.trim().length === 0}>
              <GitMerge size={13} strokeWidth={1.8} aria-hidden />
              {sending ? "Sending…" : "Merge back"}
            </Button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
