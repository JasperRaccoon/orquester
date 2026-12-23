import React from "react";
import { MessagesSquare, Plus } from "lucide-react";
import type { AgentConversationSummary, RegistryEntry } from "@orquester/api";
import { getRegistryIcon } from "../../icons";
import { useProjectBox } from "../boxes/surfaces/box-data";
import { useRegistry } from "../../hooks";
import { useAppStore } from "../../store/app";
import { launchWithNotice } from "../../lib/launch-notice";
import { relativeTime } from "../../lib/relative-time";
import { resumeAccountId } from "../../lib/resume-account";
import { canOpenChat, isResumableByInstalledAgent } from "../../lib/session-kind";
import { runtimeModeForAgent } from "../../lib/chat-prefs";
import { resolveLaunchModel } from "../../lib/launch-models";
import { useProviderSnapshot } from "../../lib/agent-chat/hooks";
import { cn } from "../../lib/cn";

const SkeletonRow: React.FC = () => (
  <div className="flex items-center gap-3 rounded-lg px-3 py-2.5">
    <div className="h-7 w-7 shrink-0 animate-pulse rounded-md bg-neutral-800/70" />
    <div className="min-w-0 flex-1 space-y-1.5">
      <div className="h-3 w-2/5 animate-pulse rounded bg-neutral-800/70" />
      <div className="h-2.5 w-1/5 animate-pulse rounded bg-neutral-800/50" />
    </div>
  </div>
);

/**
 * The model a launch from this surface uses.
 *
 * **A launch must always name a model**: the host validates
 * `modelSelection.model` as a non-empty string at thread creation, so the
 * placeholder this surface used to send (`{ model: "" }`, "let the provider
 * decide") was refused and every one-click launcher here was dead. The
 * catalogue is on the client, so the client resolves the default.
 *
 * Its own hook per row because `useProviderSnapshot` is keyed by registry id
 * and a row knows only its own.
 */
function useLaunchModel(refId: string): string | null {
  const snapshot = useProviderSnapshot(refId);
  const preferred = useAppStore((s) => s.preferredModelByAgent[refId]);
  return resolveLaunchModel({ snapshot, preferred });
}

/** Quick start: one click, this agent's default model, nothing else pinned. */
const QuickStartButton: React.FC<{ agent: RegistryEntry }> = ({ agent }) => {
  const openTab = useAppStore((s) => s.openTab);
  const setNotice = useAppStore((s) => s.setNotice);
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const model = useLaunchModel(agent.id);
  const launchSelectionFor = useAppStore((s) => s.launchSelectionFor);
  const refId = agent.id;

  return (
    <button
      type="button"
      // No account pin: that is the "+" menu's chip. The model is not a pin
      // either — it is this agent's own default, which the host requires us to
      // name.
      onClick={() => {
        if (!model) {
          setNotice({
            title: agent.name,
            message: "Still loading this agent's models — try again in a moment."
          });
          return;
        }
        launchWithNotice(
          openTab({
            kind: "agent-chat",
            refId: agent.id,
            title: agent.name,
            chat: {
              modelSelection: launchSelectionFor(refId, model),
              runtimeMode: runtimeModeForAgent(chatPrefs, agent.id)
            }
          }),
          agent.name
        );
      }}
      title={`New ${agent.name} chat`}
      className={cn(
        "flex min-w-0 max-w-full items-center gap-1.5 rounded-md border border-neutral-800 px-2.5 py-1.5 text-[12px] text-neutral-400",
        "transition-colors hover:border-neutral-700 hover:bg-neutral-900 hover:text-neutral-200 active:bg-neutral-800",
        "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
        "coarse:min-h-10 coarse:px-3 coarse:text-[13px]"
      )}
    >
      <Plus size={12} className="shrink-0" aria-hidden />
      <span className="shrink-0">{getRegistryIcon("agent", agent.id, 13)}</span>
      <span className="truncate">{agent.name}</span>
    </button>
  );
};

/** One past conversation, one click from being picked up again. */
const ResumeRow: React.FC<{
  conversation: AgentConversationSummary;
  agentName: string;
  /** Called once the resumed tab has been requested (the empty chat closes itself). */
  onPicked?: () => void;
}> = ({ conversation, agentName, onPicked }) => {
  const openTab = useAppStore((s) => s.openTab);
  const setNotice = useAppStore((s) => s.setNotice);
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const preferredAccountByAgent = useAppStore((s) => s.preferredAccountByAgent);
  const refId = conversation.agentRefId;
  const model = useLaunchModel(refId);
  const launchSelectionFor = useAppStore((s) => s.launchSelectionFor);

  const resume = () => {
    if (!model) {
      setNotice({
        title: agentName,
        message: "Still loading this agent's models — try again in a moment."
      });
      return;
    }
    // Identity matters on a resume: the transcript only exists inside one HOME.
    // Prefer the home the daemon read the row out of; otherwise fall back to the
    // same per-agent account the "+" menu would launch with (a bare launch would
    // take the daemon default instead, which may be a different home).
    const accountId = resumeAccountId(conversation, preferredAccountByAgent[refId]);
    const opened = openTab({
        kind: "agent-chat",
        refId,
        // The tab reads as the thread it continues, not as the agent.
        title: conversation.title || agentName,
        accountId,
        chat: {
          accountId,
          modelSelection: launchSelectionFor(refId, model),
          runtimeMode: runtimeModeForAgent(chatPrefs, refId),
          resume: { home: conversation.home ?? "system", conversationId: conversation.id }
        }
      });
    launchWithNotice(opened, agentName);
    // AFTER the resumed tab exists and is active — closing the empty tab first
    // flashed the project overview between the two (owner, 2026-09-22). Only
    // when a tab did open: a refused or duplicate launch keeps this one.
    if (onPicked) void opened.then((session) => session && onPicked(), () => undefined);
  };

  return (
    <button
      type="button"
      onClick={resume}
      title={conversation.preview || conversation.title}
      className={cn(
        "flex w-full min-w-0 items-center gap-3 rounded-lg px-3 py-2.5 text-left transition-colors",
        "hover:bg-neutral-900 active:bg-neutral-800/70",
        "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
      )}
    >
      <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md bg-neutral-900 text-neutral-400">
        {getRegistryIcon("agent", conversation.agentRefId, 15)}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-[13px] text-neutral-200">{conversation.title}</span>
        <span className="block truncate text-[11px] text-neutral-500">{agentName}</span>
      </span>
      <span className="shrink-0 text-[11px] tabular-nums text-neutral-500">
        {relativeTime(conversation.updatedAt)}
      </span>
    </button>
  );
};

/**
 * Shown instead of a bare "no tabs open" message when a project has none: the
 * past agent conversations for this project, newest first, one click from
 * resuming — plus a quick-start row for the installed agents.
 *
 * The scan is server-side and slow-ish (~1s on a busy project), so it goes
 * through the store's per-project cache; a missing cache entry (not an empty
 * array) is what "still loading" means here.
 */
/**
 * The resumable-conversation list on its own, so an EMPTY chat tab can offer
 * it too: a fresh thread has nothing to show, and "resume" otherwise lives
 * only in the project overview and the "+" menu (owner request, 2026-09-22).
 * `onPicked` fires after the resumed tab is requested — the empty chat uses it
 * to close itself, so the user is not left with two tabs.
 */
export const RecentConversationsList: React.FC<{
  projectPath: string;
  onPicked?: () => void;
  /** Rendered when the scan finds nothing resumable. */
  empty?: React.ReactNode;
  /** Only conversations this adapter can resume (a Claude tab lists Claude's). */
  adapter?: NonNullable<RegistryEntry["chat"]>["adapter"];
  /** Newest-first cap; absent means every row. */
  limit?: number;
}> = ({ projectPath, onPicked, empty, adapter, limit }) => {
  const registry = useRegistry();
  const loadAgentConversations = useAppStore((s) => s.loadAgentConversations);
  const cached = useAppStore((s) => s.agentConversationsByProject[projectPath]);
  const missing = cached === undefined;

  // Re-run whenever the cache is MISSING, not only on mount: every session
  // open/close in the project drops the key (so a fresh transcript shows up),
  // and a list that only loaded once then sat on its skeleton forever —
  // switching between empty chat tabs is exactly that sequence.
  React.useEffect(() => {
    if (missing) void loadAgentConversations(projectPath);
  }, [projectPath, missing, loadAgentConversations]);

  // Client-side paging over the scan: `limit` rows first, "load more" appends
  // another page. Reset when the project or the provider filter changes.
  const [shown, setShown] = React.useState(limit ?? Number.POSITIVE_INFINITY);
  React.useEffect(() => {
    setShown(limit ?? Number.POSITIVE_INFINITY);
  }, [projectPath, adapter, limit]);

  const agents = registry.agents;
  const resumable = React.useMemo(() => {
    const byId = new Map<string, RegistryEntry>(agents.map((a) => [a.id, a]));
    return (cached ?? []).filter((c) => {
      if (!isResumableByInstalledAgent(c, byId)) return false;
      return adapter === undefined || byId.get(c.agentRefId)?.chat?.adapter === adapter;
    });
  }, [cached, agents, adapter]);
  const visible = resumable.slice(0, shown);
  const hidden = resumable.length - visible.length;
  const agentName = (refId: string) => agents.find((a) => a.id === refId)?.name ?? refId;

  return (
    <div className="space-y-0.5">
      {cached === undefined && Array.from({ length: 4 }, (_, i) => <SkeletonRow key={i} />)}
      {cached !== undefined && resumable.length === 0 ? empty ?? null : null}
      {visible.map((conversation) => (
        <ResumeRow
          key={`${conversation.agentRefId}:${conversation.id}`}
          conversation={conversation}
          agentName={agentName(conversation.agentRefId)}
          onPicked={onPicked}
        />
      ))}
      {hidden > 0 && limit !== undefined ? (
        <button
          type="button"
          onClick={() => setShown((count) => count + limit)}
          className={cn(
            "mt-1 flex w-full items-center justify-center rounded-lg border border-neutral-800 px-3 py-2 text-[12px] text-neutral-400",
            "transition-colors hover:border-neutral-700 hover:bg-neutral-900 hover:text-neutral-200 active:bg-neutral-800",
            "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:min-h-10"
          )}
        >
          Load more conversations ({hidden} more)
        </button>
      ) : null}
    </div>
  );
};

export const ProjectOverview: React.FC<{ projectPath: string }> = ({ projectPath }) => {
  const registry = useRegistry();
  const loadAgentConversations = useAppStore((s) => s.loadAgentConversations);
  const cached = useAppStore((s) => s.agentConversationsByProject[projectPath]);

  React.useEffect(() => {
    void loadAgentConversations(projectPath);
  }, [projectPath, loadAgentConversations]);

  const agents = registry.agents;
  // Agent tabs are chat only (§1), so "quick start" lists exactly the installed
  // entries an adapter can drive — a detect-only row has no launch path left.
  const box = useProjectBox(projectPath);
  const quickStart = agents.filter((a) =>
    a.enabled && canOpenChat(a.id) && !(box && a.chat?.adapter === "antigravity")
  );

  /**
   * A conversation is offerable when the entry that would run it is installed
   * and has an adapter: chat resumes under the conversation's own HOME (§5.3).
   */
  const resumable = React.useMemo(() => {
    const byId = new Map<string, RegistryEntry>(agents.map((a) => [a.id, a]));
    return (cached ?? []).filter((c) => isResumableByInstalledAgent(c, byId));
  }, [cached, agents]);

  const agentName = (refId: string) => agents.find((a) => a.id === refId)?.name ?? refId;

  return (
    <div className="mx-auto flex h-full min-h-0 w-full max-w-2xl flex-col px-3 py-5 sm:px-6 sm:py-8 short:!py-3">
      <div className="mb-3 shrink-0 px-3 sm:px-0">
        <h2 className="text-sm font-medium text-neutral-200">Recent conversations</h2>
        <p className="mt-0.5 text-xs text-neutral-500">
          Pick one up where you left off, or start something new below.
        </p>
      </div>

      <div className="-mx-1 min-h-0 flex-1 space-y-0.5 overflow-y-auto overscroll-contain px-1">
        {cached === undefined && Array.from({ length: 4 }, (_, i) => <SkeletonRow key={i} />)}

        {cached !== undefined && resumable.length === 0 && (
          <div className="flex h-full flex-col items-center justify-center gap-3 px-3 py-10 text-center short:py-4">
            <MessagesSquare size={32} strokeWidth={1.25} className="text-neutral-700 short:hidden" aria-hidden />
            <div className="space-y-1">
              <p className="text-sm font-medium text-neutral-300">No conversations yet</p>
              <p className="max-w-sm text-xs text-neutral-500">
                Start one below, or with the &quot;+&quot; button in the top bar.
              </p>
            </div>
          </div>
        )}

        {resumable.map((conversation) => (
          <ResumeRow
            key={`${conversation.agentRefId}:${conversation.id}`}
            conversation={conversation}
            agentName={agentName(conversation.agentRefId)}
          />
        ))}
      </div>

      {quickStart.length > 0 && (
        <div className="mx-3 mt-4 flex shrink-0 flex-wrap gap-1.5 border-t border-neutral-800 pt-4 sm:mx-0 short:mt-2 short:pt-2">
          {quickStart.map((agent) => (
            <QuickStartButton key={agent.id} agent={agent} />
          ))}
        </div>
      )}
    </div>
  );
};
