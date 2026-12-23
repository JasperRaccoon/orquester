import React, { useEffect, useMemo, useState } from "react";
import { Dot, ShieldCheck, Workflow as WorkflowIcon } from "lucide-react";
import { cn } from "../../lib/cn";
import { SessionStatusDot } from "../ui/session-status-dot";
import { LimitedMarker } from "../ui/limited-marker";
import { ContextMenu } from "../ui/context-menu";
import {
  resolveSidebarThreadStatus,
  shouldRecedeSidebarThread
} from "../../lib/agent-chat/status.logic";
import { getRegistryIcon } from "../../icons";
import { useApi } from "../../context/orquester-context";
import { useIsDesktop, useMediaQuery } from "../../hooks";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import {
  cachedProjectIndex,
  ensureProjectIndex,
  refreshProjectIndex,
  useProjectIndex
} from "../../lib/project-index";
import { agentRepo, groupAgentSessionsByRepo } from "../../lib/opened-agents";
import { useRepoIdentities } from "../../lib/repo-identities/hooks";
import { RepoIcon } from "../repo/RepoIcon";
import { serverViewOpen, useAppStore, useThreadUnread } from "../../store/app";
import { WorkflowAttention, useWorkflowAttention } from "../workflows/runs/WorkflowAttention";
import { useGateAttention } from "../../lib/workflows/gate-hooks";
import {
  attentionKey,
  focusAgentSession,
  isFlaggedBucket,
  nextSeenKeys,
  summarizeAgentSessions,
  useAgentSessions,
  verifiedAgentSessions,
  type AgentSessionEntry
} from "../attention";
import { CountPill, SectionHeader } from "./parts";
import { SIDEBAR_OVERLAY_QUERY, useSidebarOverlayOpen } from "./sidebar-view";
import { LineageMark } from "../agent-chat/LineageMark";
// boxes:
import { useProjectBox } from "../boxes/surfaces/box-data";
import { AgentCardBoxBadge, AgentCardBoxBanner } from "../boxes/surfaces/BoxBadge";

/**
 * One agent, as a card: its icon, title and `workspace / project`, with the
 * status dot on the right. The visible chat reads as selected (a raised card
 * with a ring).
 *
 * Cards **recede** when they want nothing from you (§7.7).
 *
 * *T3: `Sidebar.logic.ts:820-833`.* The rule itself lives in `status.logic.ts`;
 * this supplies the card's three inputs and paints the result. `isUnread` is
 * the per-device "finished since you last looked" signal, which is what keeps a
 * settled agent loud until it has been read — the daemon's `needsAttentionAt`
 * still drives the status dot and the Attention Center, and this refines that
 * rather than replacing it.
 */
const AgentCard: React.FC<{
  entry: AgentSessionEntry;
  parentTitle?: string | undefined;
  /** The project's remote repo (spec 2026-10-18 §5): its icon leads the project line. */
  repo?: { repoKey: string; label: string | undefined } | null;
}> = ({ entry, parentTitle, repo }) => {
  const markTabUnread = useAppStore((s) => s.markTabUnread);
  const unread = useThreadUnread(entry.session.id);
  const activeInProject = useAppStore(
    (s) => s.activeTabByProject[entry.session.projectPath] === entry.session.id
  );
  const inOpenProject = useAppStore((s) => s.currentProject?.path === entry.session.projectPath);
  const serverViewShowing = useAppStore(serverViewOpen);
  const onScreen = activeInProject && inOpenProject && !serverViewShowing;
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // Right-click, or a long press on a touch screen (iOS fires no `contextmenu`).
  const press = useLongPress((point) => setMenu(point));
  // boxes: the project's box badge, and the destroyed banner (§8.10, §9.3).
  const boxView = useProjectBox(entry.project.path, entry.project.box);

  const recede =
    entry.session.kind === "agent-chat" &&
    shouldRecedeSidebarThread({
      status: resolveSidebarThreadStatus(entry.session),
      isUnread: unread,
      isSelected: activeInProject
    });

  // Offered only where there is a turn to have missed — the same rule the tab
  // strip's menu uses.
  const canMarkUnread =
    entry.session.kind === "agent-chat" && Boolean(entry.session.latestTurn?.completedAt);

  return (
    <>
      <button
        type="button"
        onClick={() => focusAgentSession(entry)}
        {...(canMarkUnread ? press : {})}
        aria-current={onScreen ? "page" : undefined}
        className={cn(
          "flex w-full min-w-0 items-center gap-3 rounded-xl border px-3 py-2 text-left active:bg-neutral-800",
          LONG_PRESS_SURFACE,
          "transition-[background-color,border-color,opacity]",
          "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
          onScreen
            ? "border-neutral-600 bg-neutral-800/80"
            : "border-neutral-800 bg-neutral-900/60 hover:border-neutral-700 hover:bg-neutral-800/50",
          recede ? "opacity-60 hover:opacity-100" : "opacity-100"
        )}
      >
        <span className="flex h-5 w-5 shrink-0 items-center justify-center text-neutral-400">
          {getRegistryIcon(entry.session.kind, entry.session.refId, 17)}
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="flex min-w-0 items-center gap-1">
            {/* A fork or a delegated task (spec 2026-10-14 §6), titled with its parent. */}
            <LineageMark lineage={entry.session.lineage} parentTitle={parentTitle} />
            <span className="min-w-0 truncate text-[13px] text-neutral-100" title={entry.session.title}>
              {entry.session.title}
            </span>
          </span>
          <span className="flex min-w-0 items-center gap-1.5 text-xs text-neutral-500">
            {repo && (
              <span title={repo.label} className="flex shrink-0">
                <RepoIcon repoKey={repo.repoKey} size={14} />
              </span>
            )}
            <span
              className="min-w-0 truncate"
              title={`${entry.project.workspace ? `${entry.project.workspace} / ` : ""}${entry.project.name}`}
            >
              {entry.project.workspace ? `${entry.project.workspace} / ` : ""}
              {entry.project.name}
            </span>
            {boxView ? <AgentCardBoxBadge view={boxView} /> : null}
          </span>
          {boxView ? <AgentCardBoxBanner view={boxView} /> : null}
        </span>
        {unread && (
          <span
            aria-label="Unread"
            title="Finished since you last looked"
            className="h-1.5 w-1.5 shrink-0 rounded-full bg-neutral-300"
          />
        )}
        <LimitedMarker session={entry.session} />
        <SessionStatusDot
          sessionId={entry.session.id}
          status={entry.session.status}
          backgroundLiveness={entry.session.backgroundLiveness}
          goal={entry.session.goal}
          unread={unread}
        />
      </button>
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={[
            {
              label: "Mark unread",
              icon: <Dot size={13} />,
              onClick: () => markTabUnread(entry.session.id)
            }
          ]}
          onClose={() => setMenu(null)}
          title={entry.session.title}
        />
      )}
    </>
  );
};

/**
 * Sidebar "Opened agents" section: every agent session across every
 * workspace, as cards, in a stable order — by the git repo its project
 * belongs to (every checkout of one remote side by side), never reshuffled by
 * activity. Status stays on each card's dot.
 *
 * Every agent is shown. `Ctrl+Shift+A` still walks the bucket-derived Needs-Attention
 * list (see GlobalShortcutListener) — display order doesn't change it.
 *
 * "Seen" semantics: an attention episode counts as looked-at only while the
 * cards are actually on screen — on mobile, with the drawer open, and in the
 * desktop overlay mode with the panel open, since both stay mounted while
 * hidden. The count turns amber only for episodes the
 * user has genuinely not seen.
 */
export const OpenedAgents: React.FC = () => {
  const api = useApi();
  const isDesktop = useIsDesktop();
  const drawerOpen = useAppStore((s) => s.sidebarDrawerOpen);
  const workspaces = useAppStore((s) => s.workspaces);
  const workspacesLoading = useAppStore((s) => s.workspacesLoading);
  const derived = useAgentSessions();
  const index = useProjectIndex();
  const identities = useRepoIdentities();
  // Failed workflow runs: the Attention Center's other source (workflows spec §5.11).
  const workflowFailures = useWorkflowAttention().length;
  // Gates waiting for the user (spec 2026-11-10 §6.4).
  const gatesWaiting = useGateAttention().length;
  const [seenKeys, setSeenKeys] = useState<ReadonlySet<string>>(() => new Set());

  const entries = useMemo(() => verifiedAgentSessions(derived, index), [derived, index]);

  // Before any index has resolved there is nothing verified, so the badge falls
  // back to the store-derived list: it can over-count by sessions living in
  // archived projects of other workspaces, but a fail-closed zero would blank
  // the header counts for no reason. It settles as soon as the index resolves.
  const summarized = index === null ? derived : entries;
  const { total, flaggedCount, unseenCount, label } = useMemo(
    () => summarizeAgentSessions(summarized, seenKeys),
    [summarized, seenKeys]
  );

  // Re-verify the archived curtain whenever the session list changes shape
  // or the *workspace list* changes (`wsKey` — membership or archive flags).
  // The workspaces key is load-bearing at boot: the
  // mount fetch runs against a still-empty workspace list and publishes an
  // empty index, and without this dep nothing would ever re-verify it — the
  // section sat on "No agent sessions" until something forced a refresh. A cold
  // cache goes through `ensure` so this dedupes with the command palette /
  // cycle shortcut instead of racing them.
  const pathsKey = useMemo(
    () =>
      Array.from(new Set(derived.map((entry) => entry.session.projectPath)))
        .sort()
        .join("|"),
    [derived]
  );
  const wsKey = useMemo(
    () => workspaces.map((w) => `${w.name}:${w.isArchived ? 1 : 0}`).join("|"),
    [workspaces]
  );
  useEffect(() => {
    if (cachedProjectIndex() === null) {
      void ensureProjectIndex(api, useAppStore.getState().workspaces);
      return;
    }
    const controller = new AbortController();
    void refreshProjectIndex(api, useAppStore.getState().workspaces, controller.signal);
    return () => controller.abort();
  }, [api, pathsKey, wsKey]);

  // Invalidation (archive/restore, disconnect) nulls the cache out-of-band;
  // refetch so the section doesn't sit on "Loading…" until something changes.
  useEffect(() => {
    if (index === null) {
      void ensureProjectIndex(api, useAppStore.getState().workspaces);
    }
  }, [api, index]);

  // Mark the flagged episodes seen only while the cards are genuinely visible:
  // the phone drawer and the overlay panel stay mounted while hidden (a
  // collapsed docked panel unmounts this section).
  const overlay = useMediaQuery(SIDEBAR_OVERLAY_QUERY);
  const overlayOpen = useSidebarOverlayOpen();
  const contentVisible = isDesktop ? !overlay || overlayOpen : drawerOpen;
  const flaggedKeyString = entries
    .filter((entry) => isFlaggedBucket(entry.bucket))
    .map(attentionKey)
    .join("|");
  useEffect(() => {
    if (!contentVisible) {
      return;
    }
    const keys = flaggedKeyString ? flaggedKeyString.split("|") : [];
    setSeenKeys((prev) => nextSeenKeys(prev, keys));
  }, [contentVisible, flaggedKeyString]);

  const ordered = useMemo(() => {
    if (index === null) return [];
    return groupAgentSessionsByRepo(entries, index).flatMap((group) => group.items);
  }, [entries, index]);
  // A child card's parent title, from every agent the section knows (spec 2026-10-14 §6).
  const titleById = useMemo(
    () => new Map(entries.map((entry) => [entry.session.id, entry.session.title])),
    [entries]
  );

  return (
    <section aria-label="Opened agents" className="space-y-1.5">
      <SectionHeader
        title="Opened agents"
        count={
          <>
            {(total > 0 || flaggedCount > 0) && (
              <CountPill
                tone={unseenCount > 0 ? "warn" : "default"}
                title={`${label} — Ctrl+Shift+A cycles the agents needing attention`}
              >
                {total}
                {flaggedCount > 0 && <span>· {flaggedCount}</span>}
              </CountPill>
            )}
            {gatesWaiting > 0 && (
              <CountPill
                tone="warn"
                title={`${gatesWaiting} workflow decision${gatesWaiting === 1 ? "" : "s"} waiting for you`}
              >
                <ShieldCheck size={11} aria-hidden />
                {gatesWaiting}
              </CountPill>
            )}
            {workflowFailures > 0 && (
              <CountPill
                tone="danger"
                title={`${workflowFailures} failed workflow run${workflowFailures === 1 ? "" : "s"}`}
              >
                <WorkflowIcon size={11} aria-hidden />
                {workflowFailures}
              </CountPill>
            )}
          </>
        }
      />

      <WorkflowAttention touch={!isDesktop} />
      {/* An index built before the workspace list loaded is empty-but-
          resolved — that's "still loading", not "no sessions". */}
      {index === null || (entries.length === 0 && workspacesLoading) ? (
        <div role="status" aria-label="Loading agents" className="space-y-1.5">
          <div className="h-[52px] animate-pulse rounded-xl border border-neutral-800 bg-neutral-900/60 motion-reduce:animate-none" />
        </div>
      ) : entries.length === 0 ? (
        <p className="rounded-xl border border-dashed border-neutral-800 px-3 py-2.5 text-xs text-neutral-500">
          {index.incomplete
            ? "No agent sessions in the workspaces that loaded"
            : "No agents running. Open a project and start a chat from its tab bar."}
        </p>
      ) : (
        <div className="space-y-1.5">
          {ordered.map((entry) => (
            <AgentCard
              key={entry.session.id}
              entry={entry}
              repo={agentRepo(entry, index, identities)}
              parentTitle={
                entry.session.lineage
                  ? titleById.get(entry.session.lineage.parentThreadId)
                  : undefined
              }
            />
          ))}
        </div>
      )}
    </section>
  );
};
