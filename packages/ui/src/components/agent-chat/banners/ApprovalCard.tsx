// Ported from T3 Code (MIT): apps/web/src/components/chat/ComposerPendingApprovalPanel.tsx,
// apps/web/src/components/chat/ComposerPendingApprovalActions.tsx
import React from "react";
import { Ellipsis, FilePen, FileSearch, KeyRound, Plug, SquareTerminal, TriangleAlert, type LucideIcon } from "lucide-react";
import type { ApprovalDecision, PendingApproval, ProviderRequestKind, ThreadItem } from "@orquester/api/agent-chat";

import { cn } from "../../../lib/cn";
import { Button } from "../../ui/button";
import { BannerCard, Kbd } from "../primitives";
import { ComposerMenuRow, ComposerPopover } from "../primitives/ComposerPopover";
import {
  approvalDetailAriaLabel,
  approvalDetailIsProse,
  approvalKindLabel,
  splitApprovalOptions
} from "./banner-model";
import { APPROVAL_DETAIL_UNAVAILABLE, resolveApprovalDetail } from "./approval-detail";
import { CARD_DECISION, CARD_WELL, CARD_WELL_HEIGHT, DiffLines } from "./card-parts";

const KIND_ICON: Record<ProviderRequestKind, LucideIcon> = {
  command: SquareTerminal,
  "file-read": FileSearch,
  "file-change": FilePen,
  "mcp-elicitation": Plug,
  permission: KeyRound
};

export interface ApprovalCardProps {
  approval: PendingApproval;
  /** How many approvals are queued behind this one; renders as `1/N`. */
  pendingCount: number;
  /** A decision for this request is in flight: every control is disabled. */
  isResponding: boolean;
  /**
   * The thread's items, so a request carrying no `detail` can be joined to the
   * tool call it gates by `toolUseId` (E2E E7). Optional: without it the card
   * falls back to the request's own detail, and says so when there is none.
   */
  entries?: readonly ThreadItem[];
  onRespond: (decision: ApprovalDecision) => void;
}

/**
 * The approval card: the question, then the thing itself, then the decision.
 *
 * `variant="warning"` with `density="spacious"` is not decoration: this is the
 * one card a turn is blocked on, and T3 picks exactly that pair for it.
 *
 *  - **The detail block is capped, scrollable and keyboard-focusable.** A long
 *    command must be readable without leaving the card, which is what
 *    `tabIndex={0}` buys; dropping it makes a long command unreachable for
 *    anyone not using a mouse. A command wraps (every part of it is part of
 *    what is approved); a diff keeps its lines and scrolls sideways; an
 *    `mcp-elicitation` renders prose.
 *  - **Approve is the one accent button, last in the row**, so Shift+Tab from
 *    the composer lands on it. Decline sits beside it; every other advertised
 *    option is in the overflow. With no advertised options the offered set is
 *    §4.3's default four, which puts "Always allow this session" and "Cancel"
 *    in that menu — it falls out of the split rather than being spelled twice.
 *  - **An option's `warning` is said on the card**, and is its button's
 *    `aria-description`. The string is the provider's own (a prompt-injection
 *    notice, typically) and is never paraphrased.
 *
 * Under the detail, **why the provider asked** (`approval.reason`) when it
 * said: Claude's `decisionReason` — an ask rule, a path outside the
 * workspace, a safety check — or Codex's own reason. Plain text, absent when
 * the provider gave none.
 *
 * It never steals focus and is never a modal: the user can keep typing with an
 * approval sitting there (§7.5) — and sending that message declines the
 * request and redirects the agent (the composer says so).
 *
 * *T3: `ComposerPendingApprovalPanel.tsx:17-63`,
 * `ComposerPendingApprovalActions.tsx:23-108`.*
 */
/**
 * The line under the card's title: the MCP server that asks, and whether a
 * subagent asked — a message sent over its card goes to that subagent.
 */
function approvalCardDescription(
  approval: Pick<PendingApproval, "appName" | "requestingAgentId">
): string | undefined {
  if (approval.requestingAgentId === undefined) return approval.appName;
  return approval.appName ? `${approval.appName} · asked by a subagent` : "Asked by a subagent";
}

export function ApprovalCard({
  approval,
  pendingCount,
  isResponding,
  entries,
  onRespond
}: ApprovalCardProps): React.ReactElement {
  const label = approvalKindLabel(approval.requestKind);
  const detail = resolveApprovalDetail(approval, entries);
  // An elicitation is prose; a diff must stay monospaced whatever the kind.
  const prose = approvalDetailIsProse(approval.requestKind) && !detail.isDiff;
  const { primary, overflow } = splitApprovalOptions(approval.options);
  // The answer that lets it happen reads last, whatever order the provider listed them in.
  const decisions = [...primary].sort((left, right) => Number(left.decision === "accept") - Number(right.decision === "accept"));
  const warnings = [...new Set(primary.flatMap((option) => (option.warning ? [option.warning] : [])))];
  const Icon = KIND_ICON[approval.requestKind] ?? KeyRound;

  return (
    <BannerCard
      variant="warning"
      density="spacious"
      icon={<Icon size={15} aria-hidden />}
      title={label}
      description={approvalCardDescription(approval)}
      counter={pendingCount > 1 ? `1/${pendingCount}` : undefined}
      footnote={
        <span className="hidden items-center gap-1.5 fine:[@container(min-width:30rem)]:flex">
          <Kbd combo="Shift+Tab" />
          to answer from the keyboard
        </span>
      }
      actions={
        <>
          {overflow.length > 0 ? (
            <ComposerPopover
              align="end"
              width="w-64"
              label={`${label} — more options`}
              renderTrigger={(triggerProps) => (
                <Button
                  {...triggerProps}
                  type="button"
                  variant="ghost"
                  size="icon"
                  disabled={isResponding}
                  aria-label="More approval options"
                  title="More approval options"
                  className="h-8 w-8 shrink-0"
                >
                  <Ellipsis size={16} aria-hidden />
                </Button>
              )}
            >
              {(close) =>
                overflow.map((option) => (
                  <ComposerMenuRow
                    key={option.decision}
                    disabled={isResponding}
                    aria-description={option.warning}
                    title={option.warning}
                    hint={option.warning}
                    icon={
                      option.warning ? <TriangleAlert size={14} className="text-warn" aria-hidden /> : undefined
                    }
                    onClick={() => {
                      close();
                      onRespond(option.decision);
                    }}
                  >
                    {option.label}
                  </ComposerMenuRow>
                ))
              }
            </ComposerPopover>
          ) : null}
          {decisions.map((option) => (
            <Button
              key={option.decision}
              type="button"
              variant={option.decision === "accept" ? "default" : "secondary"}
              disabled={isResponding}
              aria-description={option.warning}
              title={option.warning}
              onClick={() => onRespond(option.decision)}
              className={CARD_DECISION}
            >
              <span className="max-w-48 truncate">{option.label}</span>
            </Button>
          ))}
        </>
      }
    >
      <div
        aria-label={approvalDetailAriaLabel(approval.requestKind)}
        tabIndex={0}
        className={cn(
          CARD_WELL,
          CARD_WELL_HEIGHT,
          detail.isDiff ? "whitespace-pre font-mono" : "whitespace-pre-wrap [overflow-wrap:anywhere]",
          !detail.isDiff && (prose ? "font-sans text-ui" : "font-mono")
        )}
      >
        {detail.text === null ? (
          <span className="font-sans text-warn-300">{APPROVAL_DETAIL_UNAVAILABLE}</span>
        ) : detail.isDiff ? (
          <DiffLines text={detail.text} />
        ) : (
          detail.text
        )}
      </div>
      {approval.reason ? (
        <p
          data-approval-reason="true"
          className="mt-2 min-w-0 whitespace-pre-wrap break-words text-xs text-neutral-400"
        >
          {approval.reason}
        </p>
      ) : null}
      {warnings.map((warning) => (
        <p key={warning} className="mt-2 flex min-w-0 items-start gap-1.5 text-xs text-warn-300">
          <TriangleAlert size={13} className="mt-0.5 shrink-0" aria-hidden />
          <span className="min-w-0 break-words">{warning}</span>
        </p>
      ))}
    </BannerCard>
  );
}
