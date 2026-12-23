import React from "react";

import type { AgentChatTimelineRow } from "../../../../lib/agent-chat/contracts";
import { VisualFrame } from "../../visual/VisualFrame";
import { useTimelineRowContext } from "../context";

/**
 * An agent's published page (spec 2026-10-14 §2.5): framed inline in place of
 * its `html_render` tool row, as wide as the column. Keyed by the
 * page, so the frame — and the page's own state — survives re-derivation.
 */
export function VisualRow({
  row
}: {
  row: Extract<AgentChatTimelineRow, { kind: "visual" }>;
}): React.ReactElement | null {
  const { sessionId } = useTimelineRowContext();
  if (sessionId === undefined) {
    return null;
  }
  return <VisualFrame sessionId={sessionId} htmlRender={row.htmlRender} />;
}
