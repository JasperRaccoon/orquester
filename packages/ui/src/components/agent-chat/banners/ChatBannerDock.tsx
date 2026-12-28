// Ported from T3 Code (MIT): apps/web/src/components/chat/ChatComposer.tsx:6131-6274,
// apps/web/src/components/chat/ComposerBannerStack.tsx
import React from "react";
import type {
  AttachmentRef,
  ParsedToolApprovalSummary,
  PendingApproval,
  PendingUserInput,
  SecretRequestSummary,
  ThreadItem,
  ToolApprovalAnswer
} from "@orquester/api/agent-chat";
import { MAX_TURN_ATTACHMENTS } from "@orquester/api/agent-chat";

import { cn } from "../../../lib/cn";
import { errorStatus } from "../../../lib/error-text";
import { fetchToolApprovalDetail, markToolApprovalClosed } from "../../../lib/agent-tools/store";
import { useAppStore } from "../../../store/app";
import { useMediaQuery } from "../../../hooks/use-media-query";
import type { AgentChatActions } from "../../../lib/agent-chat/contracts";
import type { ChatBannerDockProps } from "../contracts";
import { BannerCard } from "../primitives";
import { TimelineRowContext, useTimelineRowContext, type TimelineRowContextValue } from "../timeline/context";
import { prepareImageForUpload } from "../composer/composer-image-fit";
import { ApprovalCard } from "./ApprovalCard";
import { McpAppConsentCard } from "./McpAppConsentCard";
import { mcpAppConsents, type McpAppConsentRequest } from "../../../lib/agent-chat/mcp-app-consent";
import { BackgroundLivenessBanner } from "./BackgroundLivenessBanner";
import { PlanReadyBanner } from "./PlanReadyBanner";
import { QuestionCard, type QuestionAttachment } from "./QuestionCard";
import { SecretRequestCard, type SecretRequestAnswer } from "./SecretRequestCard";
import { ToolApprovalCard } from "./ToolApprovalCard";
import { useToolApprovals } from "./use-tool-approvals";
import {
  resolveDockCard,
  showBackgroundLivenessBanner,
  sortBannerStack,
  toolApprovalAnswerFailure,
  type BannerPriority,
  type BannerVariantName,
  type DockCard
} from "./banner-model";
import { questionAttachmentKey } from "./pending-answer";

/**
 * One ambient message in the notice stack above the primary card.
 *
 * Not part of {@link ChatBannerDockProps}: the dock accepts a superset of the
 * shared contract so the integration layer can hand it things the contract
 * does not name yet, without any surface having to change that file.
 */
export interface DockNotice {
  id: string;
  variant: BannerVariantName;
  priority?: BannerPriority;
  title: React.ReactNode;
  description?: React.ReactNode;
  icon?: React.ReactNode;
  /** A second row under the title (`BannerCard`'s body): actions that would crowd a narrow first row. */
  body?: React.ReactNode;
  onDismiss?: () => void;
}

export interface ChatBannerDockExtraProps {
  /**
   * `true` while a turn is working. The liveness banner is **hidden** then,
   * because the composer already carries a Stop; it is the only stop
   * affordance once the turn settles.
   *
   * The shared contract expects the caller to have nulled `backgroundLiveness`
   * in that case; passing this instead — or as well — makes the rule hold here
   * rather than depending on every caller remembering it.
   */
  isTurnWorking?: boolean;
  /** Enables per-question attachments. Without it the card has none. */
  uploadAttachment?: AgentChatActions["uploadAttachment"];
  /** The general notice stack. Sorted activity-first, then by severity. */
  notices?: readonly DockNotice[];
  /** `false` while this tab is open but not visible — gates the digit keys. */
  active?: boolean;
  /**
   * The thread's items, so a file-change approval carrying no `detail` can be
   * joined to the tool call it gates and show its paths and diff.
   */
  entries?: readonly ThreadItem[];
  /**
   * The pending proposal's own title, for the "Plan ready" card's description
   * slot. Without it the banner names a plan the user cannot identify.
   *
   * *The boolean `actionableProposedPlan` still gates the card.*
   */
  planTitle?: string | null;
  /**
   * The thread's pending `request_secret` cards, oldest first;
   * the first is shown, after approvals and questions.
   */
  secretRequests?: readonly SecretRequestSummary[];
  /** Answers one; resolves once the daemon took it, rejects with the HTTP status (or null). */
  onAnswerSecret?: (requestId: string, answer: SecretRequestAnswer) => Promise<void>;
  /**
   * The chat's pending Orquester approval cards, oldest first. Absent: the dock
   * reads them itself (`useToolApprovals`) — the chat view passes nothing; a render check passes
   * fixtures.
   */
  toolApprovals?: readonly ParsedToolApprovalSummary[];
  /**
   * The project directory, so a question's markdown resolves a relative image
   * against it and reads it through the file API, as the timeline does.
   */
  projectPath?: string;
  /** Opens a workspace-relative link of a question in an editor tab, as the timeline does. */
  onOpenFile?: (path: string) => void;
}

/** What the dock's card shows: the front request of each kind and how many wait with it. */
interface DockView {
  sessionId: string;
  card: DockCard;
  approval: PendingApproval | null;
  approvalCount: number;
  toolApproval: ParsedToolApprovalSummary | null;
  toolApprovalCount: number;
  userInput: PendingUserInput | null;
  secretRequest: SecretRequestSummary | null;
  secretRequestCount: number;
  appConsent: McpAppConsentRequest | null;
  appConsentCount: number;
  planTitle: string | null;
}

const NO_SECRET_REQUESTS: readonly SecretRequestSummary[] = [];

/** Match `ac-banner-exit`: keep a dismissed notice or an answered card mounted while it leaves. */
const DISMISS_TRANSITION_MS = 220;

/**
 * The docked banner — everything that needs the user *now*, between the status
 * line and the composer.
 *
 * **Fixed priority order, one request at a time.** Approval, then an
 * Orquester approval card, then pending question, then an agent's request for
 * a secret, then the plan-ready prompt; on a phone the question takes its
 * compact layout ({@link resolveDockCard}); a `1/N` counter says how many are behind it.
 * Nothing here is ever a modal, nothing steals focus, and nothing scrolls
 * away — a request that scrolls away is a turn that hangs.
 *
 * Above the card sits the notice stack, sorted **activity first, then
 * severity**: a live thing the user is watching outranks a warning about
 * something that already happened. The background-liveness banner lives there,
 * at activity priority, and is the only stop affordance once a turn settles.
 *
 * *T3: `ChatComposer.tsx:6131-6274` (the dock and its four-branch chain);
 * `ComposerBannerStack.tsx:33-41, 91-92` (the sort).*
 */
export function ChatBannerDock({
  sessionId,
  approvals,
  userInputs,
  respondingRequestIds,
  backgroundLiveness,
  liveAgentCount,
  liveShellCount = 0,
  stopping,
  actionableProposedPlan,
  onApprove,
  onAnswer,
  onDismiss,
  onStopBackgroundWork,
  onCarryTextToDraft,
  isTurnWorking = false,
  uploadAttachment,
  notices,
  active,
  entries,
  planTitle = null,
  secretRequests = NO_SECRET_REQUESTS,
  onAnswerSecret,
  toolApprovals: toolApprovalsProp,
  projectPath,
  onOpenFile
}: ChatBannerDockProps & ChatBannerDockExtraProps): React.ReactElement | null {
  // One breakpoint governs every mobile rule in the chat surface.
  const isMobile = !useMediaQuery("(min-width: 640px)");
  const [stackExpanded, setStackExpanded] = React.useState(false);
  const [exitingNoticeId, setExitingNoticeId] = React.useState<string | null>(null);
  const dismissTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const [questionAttachments, setQuestionAttachments] = React.useState<
    Record<string, QuestionAttachment[]>
  >({});

  // More files picked for one question than it takes: said in the notice stack.
  const [attachmentNotice, setAttachmentNotice] = React.useState<string | null>(null);

  // Orquester approval cards: daemon-owned and memory-only, like the secret
  // cards; answered on their own route only. Secrets typed on one go from the card to that
  // route's body and nowhere else on this side.
  const storedToolApprovals = useToolApprovals(sessionId, toolApprovalsProp === undefined);
  const toolApprovals = toolApprovalsProp ?? storedToolApprovals;
  const api = useAppStore((state) => state.api);
  const openSettings = useAppStore((state) => state.openSettings);
  // An answer that arrived after the card ended: said here, since the card itself is gone.
  const [toolApprovalNotice, setToolApprovalNotice] = React.useState<string | null>(null);
  React.useEffect(() => setToolApprovalNotice(null), [sessionId]);
  const answerToolApproval = React.useCallback(
    async (approvalId: string, answer: ToolApprovalAnswer): Promise<void> => {
      if (!api) throw null;
      try {
        await api.answerToolApproval(sessionId, approvalId, answer);
      } catch (error) {
        const status = errorStatus(error);
        const failure = toolApprovalAnswerFailure(status);
        if (failure.closed) {
          markToolApprovalClosed(sessionId, approvalId);
          setToolApprovalNotice(failure.text);
          return;
        }
        throw status;
      }
      setToolApprovalNotice(null);
      markToolApprovalClosed(sessionId, approvalId);
    },
    [api, sessionId]
  );
  const loadToolApprovalDetail = React.useCallback(
    (approvalId: string): Promise<ParsedToolApprovalSummary | null> =>
      api ? fetchToolApprovalDetail(api, sessionId, approvalId) : Promise.resolve(null),
    [api, sessionId]
  );

  // MCP Apps: this dock is where an app of this thread
  // asks for consent. While it is mounted the thread can be asked; an app
  // asking with no dock mounted is told nobody could be (`mcp-app-consent.ts`).
  React.useEffect(() => mcpAppConsents.attachDock(sessionId), [sessionId]);
  const appConsents = React.useSyncExternalStore(
    React.useCallback((listener: () => void) => mcpAppConsents.subscribe(listener), []),
    () => mcpAppConsents.pending(sessionId),
    () => mcpAppConsents.pending(sessionId)
  );

  const live: DockView = {
    sessionId,
    card: null,
    approval: approvals[0] ?? null,
    approvalCount: approvals.length,
    toolApproval: toolApprovals[0] ?? null,
    toolApprovalCount: toolApprovals.length,
    userInput: userInputs[0] ?? null,
    secretRequest: onAnswerSecret ? (secretRequests[0] ?? null) : null,
    secretRequestCount: secretRequests.length,
    appConsent: appConsents[0] ?? null,
    appConsentCount: appConsents.length,
    planTitle
  };
  const liveCard = resolveDockCard({
    hasApproval: live.approval !== null,
    hasToolApproval: live.toolApproval !== null,
    hasUserInput: live.userInput !== null,
    hasSecretRequest: live.secretRequest !== null,
    hasActionableProposedPlan: actionableProposedPlan,
    isMobile,
    hasAppConsent: live.appConsent !== null
  });
  live.card = liveCard;
  /*
   * The last card stays mounted, with the request it showed, while it leaves:
   * the user sees where it went. It takes no input then: `inert`, and for the
   * question neither the digit keys nor the composer's text.
   */
  const heldViewRef = React.useRef<DockView | null>(null);
  if (liveCard !== null) heldViewRef.current = live;
  const [, redraw] = React.useReducer((count: number) => count + 1, 0);
  React.useEffect(() => {
    if (liveCard !== null || heldViewRef.current === null) return;
    const timer = setTimeout(() => {
      heldViewRef.current = null;
      redraw();
    }, DISMISS_TRANSITION_MS);
    return () => clearTimeout(timer);
  }, [liveCard]);
  const held = heldViewRef.current;
  const cardLeaving = liveCard === null && held !== null && held.sessionId === sessionId;
  const view = cardLeaving ? held : live;
  const { card, approval, toolApproval, userInput, secretRequest, appConsent } = view;

  /*
   * The question card renders the chat's markdown, whose images resolve
   * against the row context's `workspaceRoot`; the dock sits outside the
   * timeline's provider, so it provides one. Outside a timeline the context
   * holds its read-only fallback, which is what a card wants for the rest:
   * no row affordance applies to it.
   */
  const rowContext = useTimelineRowContext();
  const questionRowContext = React.useMemo<TimelineRowContextValue>(
    () => ({
      ...rowContext,
      sessionId,
      workspaceRoot: projectPath || undefined,
      ...(onOpenFile ? { onOpenFile } : {})
    }),
    [onOpenFile, projectPath, rowContext, sessionId]
  );

  // Per-question attachment drafts belong to one request; a new one starts
  // clean rather than inheriting the previous question's files.
  const userInputRequestId = userInput?.requestId ?? null;
  React.useEffect(() => {
    setQuestionAttachments({});
    setAttachmentNotice(null);
  }, [userInputRequestId, sessionId]);

  React.useEffect(
    () => () => {
      if (dismissTimerRef.current !== null) clearTimeout(dismissTimerRef.current);
    },
    []
  );

  const stackItems = React.useMemo(() => {
    const stackEntries: Array<DockNotice & { render: React.ReactNode }> = [];
    if (
      backgroundLiveness !== null &&
      showBackgroundLivenessBanner({ backgroundLiveness, isTurnWorking })
    ) {
      stackEntries.push({
        id: `background-liveness:${sessionId}`,
        variant: "default",
        priority: "activity",
        title: "",
        render: (
          <BackgroundLivenessBanner
            liveness={backgroundLiveness}
            liveAgentCount={liveAgentCount}
            liveShellCount={liveShellCount}
            stopping={stopping}
            onStop={onStopBackgroundWork}
          />
        )
      });
    }
    const allNotices: DockNotice[] = [...(notices ?? [])];
    if (toolApprovalNotice !== null) {
      allNotices.push({
        id: `tool-approval-notice:${sessionId}`,
        variant: "warning",
        title: "Approval",
        description: toolApprovalNotice,
        onDismiss: () => setToolApprovalNotice(null)
      });
    }
    if (attachmentNotice !== null) {
      allNotices.push({
        id: `attachment-notice:${sessionId}`,
        variant: "warning",
        title: "Attachments",
        description: attachmentNotice,
        onDismiss: () => setAttachmentNotice(null)
      });
    }
    for (const notice of allNotices) {
      stackEntries.push({
        ...notice,
        render: (
          <BannerCard
            variant={notice.variant}
            density="compact"
            icon={notice.icon}
            title={notice.title}
            description={notice.description}
            onDismiss={notice.onDismiss ? () => requestDismiss(notice) : undefined}
            {...(notice.body ? { children: notice.body } : {})}
            className={exitingNoticeId === notice.id ? "ac-banner-exit" : undefined}
          />
        )
      });
    }
    return sortBannerStack(stackEntries);
    // `requestDismiss` reads only `exitingNoticeId`, which is a dependency below.
  }, [
    attachmentNotice,
    backgroundLiveness,
    exitingNoticeId,
    isTurnWorking,
    liveAgentCount,
    liveShellCount,
    notices,
    onStopBackgroundWork,
    sessionId,
    stopping,
    toolApprovalNotice
  ]);

  // Expand the stack, let the notices resolve, and the next one would
  // otherwise arrive already open. T3 resets on exactly this condition.
  const stackCount = stackItems.length;
  React.useEffect(() => {
    if (stackCount < 2) setStackExpanded(false);
  }, [stackCount]);

  function requestDismiss(notice: DockNotice): void {
    if (!notice.onDismiss || exitingNoticeId !== null) return;
    setExitingNoticeId(notice.id);
    if (dismissTimerRef.current !== null) clearTimeout(dismissTimerRef.current);
    dismissTimerRef.current = setTimeout(() => {
      dismissTimerRef.current = null;
      setExitingNoticeId(null);
      notice.onDismiss?.();
    }, DISMISS_TRANSITION_MS);
  }

  const attachToQuestion = React.useCallback(
    (questionId: string, files: File[]) => {
      if (!uploadAttachment || !userInputRequestId) return;
      const key = questionAttachmentKey(userInputRequestId, questionId);
      // Staged plus in-flight share the budget; a file past it is never uploaded.
      const room = Math.max(0, MAX_TURN_ATTACHMENTS - (questionAttachments[key]?.length ?? 0));
      const refused = files.length - Math.min(files.length, room);
      setAttachmentNotice(
        refused > 0
          ? `Up to ${MAX_TURN_ATTACHMENTS} attachments per question. ${refused} ${refused === 1 ? "file was" : "files were"} not added.`
          : null
      );
      for (const file of files.slice(0, room)) {
        const entryKey = `${key}:${file.name}:${file.size}:${Date.now()}:${Math.random()}`;
        setQuestionAttachments((current) => ({
          ...current,
          [key]: [...(current[key] ?? []), { key: entryKey, name: file.name, status: "uploading" }]
        }));
        // A large photo goes up at the provider's size, as in the composer.
        void prepareImageForUpload(file)
          .then((prepared) => uploadAttachment(prepared, { name: prepared.name, type: prepared.type }))
          .then((ref: AttachmentRef) => {
            setQuestionAttachments((current) => ({
              ...current,
              [key]: (current[key] ?? []).map((entry) =>
                entry.key === entryKey ? { ...entry, status: "ready" as const, ref } : entry
              )
            }));
          })
          .catch(() => {
            setQuestionAttachments((current) => ({
              ...current,
              [key]: (current[key] ?? []).map((entry) =>
                entry.key === entryKey ? { ...entry, status: "failed" as const } : entry
              )
            }));
          });
      }
    },
    [questionAttachments, uploadAttachment, userInputRequestId]
  );

  const removeQuestionAttachment = React.useCallback(
    (questionId: string, entryKey: string) => {
      if (!userInputRequestId) return;
      const key = questionAttachmentKey(userInputRequestId, questionId);
      setQuestionAttachments((current) => ({
        ...current,
        [key]: (current[key] ?? []).filter((entry) => entry.key !== entryKey)
      }));
    },
    [userInputRequestId]
  );

  if (stackItems.length === 0 && card === null) return null;

  const frontItem = stackItems[0];
  const restItems = stackItems.slice(1);
  return (
    <div
      data-agent-chat-banner-dock={sessionId}
      // The gap to the composer sits here, on the element that is absent when
      // there is nothing to show, so an empty dock displaces nothing.
      className="pointer-events-auto mb-2 flex min-h-0 w-full min-w-0 flex-col gap-1.5 pt-1"
    >
      {restItems.length > 0 ? (
        <>
          <button
            type="button"
            aria-expanded={stackExpanded}
            onClick={() => setStackExpanded((value) => !value)}
            className={cn(
              "ac-press shrink-0 self-end rounded-md bg-neutral-950 px-4 py-1 text-xs font-medium text-neutral-400 coarse:py-2.5",
              "can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200",
              "focus:outline-none focus-visible:ring-1 focus-visible:ring-accent"
            )}
          >
            {stackExpanded ? "Show less" : `${restItems.length} more`}
          </button>
          <div className="ac-stack shrink-0" data-open={stackExpanded ? "true" : "false"}>
            <div className="ac-stack-panel">
              <div className="ac-stack-items flex flex-col gap-1.5">
                {restItems.map((item) => (
                  <div key={item.id} className="min-w-0">
                    {item.render}
                  </div>
                ))}
              </div>
            </div>
          </div>
        </>
      ) : null}
      {frontItem ? <div className="min-w-0 shrink-0">{frontItem.render}</div> : null}

      <div
        // What the roster steps aside for on a short screen (`ac-roster-band`).
        data-dock-card={card !== null && card !== "plan-ready" ? card : undefined}
        className={cn(
          card === null ? "hidden" : "flex min-h-0 min-w-0 flex-col",
          cardLeaving && "ac-banner-exit"
        )}
        // React 18 types no `inert`; the attribute reaches the DOM all the same.
        {...(cardLeaving ? { inert: "" } : {})}
      >
      {card === "approval" && approval ? (
        <ApprovalCard
          key={approval.requestId}
          approval={approval}
          pendingCount={view.approvalCount}
          isResponding={cardLeaving || respondingRequestIds.includes(approval.requestId)}
          entries={entries}
          onRespond={(decision) => onApprove({ requestId: approval.requestId, decision })}
        />
      ) : null}

      {card === "tool-approval" && toolApproval ? (
        <ToolApprovalCard
          key={toolApproval.approvalId}
          card={toolApproval}
          pendingCount={view.toolApprovalCount}
          isMobile={isMobile}
          onAnswer={(answer) => answerToolApproval(toolApproval.approvalId, answer)}
          onLoadFull={() => loadToolApprovalDetail(toolApproval.approvalId)}
          onOpenSettings={() => openSettings("agent-tools")}
        />
      ) : null}

      {(card === "question" || card === "question-mobile") && userInput ? (
        <TimelineRowContext.Provider value={questionRowContext}>
          <QuestionCard
            key={userInput.requestId}
            request={userInput}
            compact={card === "question-mobile"}
            isResponding={cardLeaving || respondingRequestIds.includes(userInput.requestId)}
            attachments={questionAttachments}
            onAttachFiles={uploadAttachment ? attachToQuestion : undefined}
            onRemoveAttachment={uploadAttachment ? removeQuestionAttachment : undefined}
            onSubmit={({ answers, attachmentsByQuestionId }) =>
              onAnswer({
                requestId: userInput.requestId,
                answers,
                ...(Object.keys(attachmentsByQuestionId).length > 0
                  ? { attachmentsByQuestionId }
                  : {})
              })
            }
            onDismiss={userInput.dismissible ? () => onDismiss(userInput.requestId) : null}
            onCarryTextToDraft={onCarryTextToDraft}
            active={active}
            onOpenFile={onOpenFile}
            composerSessionId={cardLeaving ? undefined : sessionId}
          />
        </TimelineRowContext.Provider>
      ) : null}

      {card === "secret" && secretRequest && onAnswerSecret ? (
        <SecretRequestCard
          key={secretRequest.requestId}
          request={secretRequest}
          pendingCount={view.secretRequestCount}
          onAnswer={(answer) => onAnswerSecret(secretRequest.requestId, answer)}
        />
      ) : null}

      {card === "app-consent" && appConsent ? (
        <McpAppConsentCard
          key={appConsent.id}
          request={appConsent}
          pendingCount={view.appConsentCount}
          onAnswer={(allowed) => mcpAppConsents.answer(appConsent.id, allowed)}
        />
      ) : null}

      {card === "plan-ready" ? <PlanReadyBanner planTitle={view.planTitle} /> : null}
      </div>
    </div>
  );
}
