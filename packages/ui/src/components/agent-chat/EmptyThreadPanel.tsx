import React from "react";
import { useRegistry } from "../../hooks";
import { getRegistryIcon } from "../../icons";
import { useAppStore } from "../../store/app";
import { RecentConversationsList } from "../main/ProjectOverview";
import { Mascot } from "../ui";

/** Newest-first rows the empty-thread panel lists; the rest stay in the overview. */
const EMPTY_PANEL_LIMIT = 10;

/**
 * What an EMPTY thread shows instead of "No messages yet.": whom you are about
 * to talk to and where, then this project's resumable conversations for that
 * provider, exactly as the project overview offers them when no tab is open.
 * Picking one opens the resumed tab and closes this empty one.
 *
 * Lives outside the timeline on purpose: it is the one piece of the chat that
 * knows about the registry (icons, names) and the resume picker, and the
 * timeline must stay importable by the render-smoke checks that cannot load
 * an SVG. The timeline only reserves the space and receives this as a node.
 */
export const EmptyThreadPanel: React.FC<{
  sessionId: string;
  projectPath: string;
  agentRefId: string;
  bottomInset: number;
}> = ({ sessionId, projectPath, agentRefId, bottomInset }) => {
  const registry = useRegistry();
  const closeTab = useAppStore((s) => s.closeTab);
  const entry = registry.agents.find((a) => a.id === agentRefId);
  const adapter = entry?.chat?.adapter;
  const agentName = entry?.name ?? agentRefId;
  const projectName = projectPath.split("/").filter(Boolean).at(-1) ?? projectPath;
  return (
    // The greeting sits a fifth of the way down whatever comes after it, so
    // it does not move when the scan answers; the list takes the rest and
    // scrolls inside.
    <div className="group/empty ac-column flex min-h-0 flex-1 flex-col pt-4 short:pt-1">
      <div aria-hidden className="min-h-0 flex-[1_1_0] short:hidden" />
      {/* On a phone on its side the composer takes most of the height: the
          greeting shrinks to its two lines so the list keeps some room. */}
      <div className="ac-text flex min-w-0 shrink-0 flex-col items-center text-center">
        <Mascot size={72} className="mb-5 short:hidden" />
        <h2 className="text-balance text-title font-semibold text-neutral-50 short:text-sm">
          What should we work on?
        </h2>
        <p className="mt-1.5 flex min-w-0 max-w-full items-center gap-1.5 text-ui text-neutral-400 short:mt-0.5">
          <span aria-hidden className="flex shrink-0 text-neutral-300">
            {getRegistryIcon("agent", agentRefId, 14)}
          </span>
          <span className="min-w-0 truncate" title={projectPath}>
            {agentName} in {projectName}
          </span>
        </p>
      </div>
      {/* The heading goes with the list: with nothing to pick up there is
          nothing to announce. */}
      <p className="ac-text mb-1 mt-9 shrink-0 text-ui font-medium text-neutral-300 group-has-[[data-no-conversations]]/empty:hidden short:mt-2">
        Pick up where you left off
      </p>
      <div className="ac-card-edge ac-scroll-thin min-h-0 flex-[4_1_0] overflow-y-auto overscroll-contain">
        <RecentConversationsList
          projectPath={projectPath}
          adapter={adapter}
          limit={EMPTY_PANEL_LIMIT}
          onPicked={() => void closeTab(sessionId)}
          empty={<span data-no-conversations hidden />}
        />
      </div>
      <div aria-hidden className="shrink-0" style={{ height: bottomInset + 12 }} />
    </div>
  );
};
