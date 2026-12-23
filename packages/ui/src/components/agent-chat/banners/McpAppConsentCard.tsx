import React from "react";
import { AppWindow } from "lucide-react";

import { cn } from "../../../lib/cn";
import type { McpAppConsentRequest } from "../../../lib/agent-chat/mcp-app-consent";
import { Button } from "../../ui/button";
import { BannerCard } from "../primitives";
import { CARD_DECISION, CARD_WELL, CARD_WELL_HEIGHT } from "./card-parts";

/**
 * An MCP App's request waiting on the user (spec 2026-10-14 §3): a tool its
 * server does not mark read-only, a message sent as the user, a file to save.
 * The approval card's shape — the detail verbatim in a scrollable, focusable
 * block, Decline / Allow under it — because it is the same decision:
 * something runs on the user's behalf. Never a modal, never steals
 * focus.
 */
export function McpAppConsentCard({
  request,
  pendingCount,
  onAnswer
}: {
  request: McpAppConsentRequest;
  /** How many app requests wait behind this one; renders as `1/N`. */
  pendingCount: number;
  onAnswer: (allowed: boolean) => void;
}): React.ReactElement {
  return (
    <BannerCard
      variant="warning"
      density="spacious"
      icon={<AppWindow size={15} aria-hidden />}
      title={request.title}
      description={`${request.appName} app`}
      counter={pendingCount > 1 ? `1/${pendingCount}` : undefined}
      actions={
        <>
          <Button type="button" variant="secondary" className={CARD_DECISION} onClick={() => onAnswer(false)}>
            Decline
          </Button>
          <Button type="button" className={CARD_DECISION} onClick={() => onAnswer(true)}>
            Allow
          </Button>
        </>
      }
    >
      <div
        aria-label={request.kind === "message" ? "Message" : request.kind === "download" ? "Files" : "Arguments"}
        tabIndex={0}
        className={cn(
          CARD_WELL,
          CARD_WELL_HEIGHT,
          "whitespace-pre-wrap [overflow-wrap:anywhere]",
          request.kind === "message" ? "font-sans text-ui" : "font-mono"
        )}
      >
        {request.detail}
      </div>
    </BannerCard>
  );
}
